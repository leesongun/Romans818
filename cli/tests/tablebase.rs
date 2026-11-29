use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "r818-tb-cli-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn run(args: &[&str], directory: &Temp) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shark"))
        .args(args)
        .current_dir(&directory.0)
        .output()
        .unwrap()
}
fn good(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn native_worker_commands_commit_redo_receipts_and_reject_stale_completed_results() {
    use shark_engine::{BoardSize, topology::capture::Normalization};
    use shark_store::{
        MutableLimits, MutableOpenLimits, ShardedPositionStore, WorkLimits,
        positions::jobs::PrepareOptions,
    };
    let directory = Temp::new();
    let source = directory.0.join("native");
    let open = MutableOpenLimits {
        cache_bytes: 3 << 20,
        open_shards: 2,
        ..Default::default()
    };
    let work = WorkLimits {
        time: None,
        work: 10000,
        states: 10000,
        transitions: 500000,
        ..Default::default()
    };
    let s = ShardedPositionStore::create(
        &source,
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        1,
        open,
    )
    .unwrap();
    s.census(MutableLimits {
        work: work.clone(),
        apply_shards: 10000,
        ..Default::default()
    })
    .unwrap();
    let package = directory.0.join("inputs");
    let mut options = PrepareOptions::default();
    options.export.jobs.work = work.clone();
    options.export.jobs.partition_bits = 1;
    assert!(s.prepare_stream(&package, options).unwrap().complete);
    let list = std::fs::read_to_string(package.join("volumes.txt")).unwrap();
    let volume = package.join(list.trim());
    let result = directory.0.join("results");
    // The parent still owns the native source lock while the worker process runs.
    good(run(
        &[
            "tablebase",
            "solve-position-bundle",
            volume.to_str().unwrap(),
            "--output",
            result.to_str().unwrap(),
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    drop(s);
    let ingest = |extra: &[&str]| {
        let mut args = vec![
            "tablebase",
            "ingest-mutable-bundle",
            source.to_str().unwrap(),
            "--job",
            volume.to_str().unwrap(),
            "--result",
            result.to_str().unwrap(),
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--no-time-limit",
            "--json",
        ];
        args.extend_from_slice(extra);
        run(&args, &directory)
    };
    let pending = ingest(&["--apply-shards", "0"]);
    assert!(!pending.status.success());
    let pending = String::from_utf8(pending.stdout).unwrap();
    assert!(pending.contains("\"pending\":true") && pending.contains("\"source_solved\":\"0\""));
    let drain = run(
        &[
            "tablebase",
            "build-mutable-shards",
            source.to_str().unwrap(),
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--max-work",
            "0",
            "--apply-shards",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    );
    assert!(!drain.status.success());
    let drain = String::from_utf8(drain.stdout).unwrap();
    assert!(drain.contains("\"pending\":false") && drain.contains("\"solved\":\"1\""));
    let replay = good(ingest(&["--max-work", "0"]));
    assert!(replay.contains("\"complete\":true") && replay.contains("\"applied\":\"0\""));
    good(run(
        &[
            "tablebase",
            "restart-mutable-solving",
            source.to_str().unwrap(),
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--json",
        ],
        &directory,
    ));
    assert!(!ingest(&[]).status.success());
    let source = ShardedPositionStore::open(&source, open).unwrap();
    assert_eq!(source.status().unwrap().source.solve_epoch, 1);
    assert_eq!(
        source
            .run(MutableLimits {
                work,
                apply_shards: 10000,
                ..Default::default()
            })
            .unwrap()
            .status
            .source
            .root_future_margin,
        Some(2)
    );
}

#[test]
fn native_local_coordinator_resumes_work_caps_and_keeps_its_saved_backend() {
    native_coordinator(false);
}
#[test]
fn native_local_coordinator_retires_consumed_files_while_preparation_and_workers_resume() {
    native_coordinator(true);
}
fn native_coordinator(retire: bool) {
    let directory = Temp::new();
    let workspace = directory.0.join("native-runner");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/graph_workers.py");
    let invoke = |max_work: &str, backend: Option<&str>| {
        let mut c = Command::new("python3");
        c.arg(&script).args([
            "--work-dir",
            workspace.to_str().unwrap(),
            "--binary",
            env!("CARGO_BIN_EXE_shark"),
            "--size",
            "2",
            "--max-seconds",
            "120",
            "--step-time-ms",
            if cfg!(debug_assertions) {
                "20000"
            } else {
                "5000"
            },
            "--workers",
            "2",
            "--max-work",
            max_work,
            "--worker-work",
            "2",
            "--ingest-work",
            "1",
            "--prepare-work",
            "3",
            "--cache-mb",
            "1",
            "--open-parts",
            "1",
            "--source-cache-mb",
            "3",
            "--source-open-shards",
            "2",
            "--source-partition-bits",
            "1",
            "--source-apply-shards",
            "10000",
            "--task-states",
            "3",
            "--shard-bits",
            "2",
            "--bundle-mb",
            "1",
            "--index-scratch-mb",
            "1",
            "--sort-mb",
            "1",
            "--scratch-mb",
            "1",
            "--max-artifact-mb",
            "16",
        ]);
        if let Some(b) = backend {
            c.args(["--source-backend", b]);
        }
        if retire {
            c.arg("--retire-jobs");
        }
        c.output().unwrap()
    };
    let first = invoke("1", Some("mutable-shards"));
    assert!(!first.status.success());
    assert!(workspace.join("source.r818md").is_dir());
    assert!(!workspace.join("source.r818db").exists());
    let complete = good(invoke("10000", None));
    assert!(
        complete.contains("\"complete\": true") && complete.contains("\"root_future_margin\": 2")
    );
    assert!(complete.contains("\"source_backend\": \"mutable-shards\""));
    assert!(complete.contains("\"applied_states_this_run\": \"94\""));
    assert!(complete.contains("\"reclaimed_preparation_journal_bytes_this_run\":"));
    assert!(!complete.contains("\"reclaimed_preparation_journal_bytes_this_run\": \"0\""));
    let mut volumes = 0;
    for entry in std::fs::read_dir(&workspace).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_dir()
            || !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("layer-")
        {
            continue;
        }
        let list = std::fs::read_to_string(path.join("volumes.txt")).unwrap();
        let checkpoint = std::fs::read(path.join("preparation.r818db")).unwrap();
        assert_eq!(checkpoint.len(), 1040);
        assert_eq!(&checkpoint[..8], b"R818PC01");
        for relative in list.lines() {
            volumes += 1;
            let input = path.join(relative);
            let result = workspace
                .join(format!(
                    "results-{}",
                    path.file_name().unwrap().to_str().unwrap()
                ))
                .join(relative)
                .with_extension("r818resultdb");
            assert_eq!(input.exists(), !retire);
            assert_eq!(result.exists(), !retire);
            assert_eq!(path.join(format!("{relative}.retired")).exists(), retire);
        }
    }
    assert!(volumes > 0);
    let replay = good(invoke("10000", None));
    assert!(
        replay.contains("\"layers_this_run\": []")
            && replay.contains("\"observed_worker_states_this_run\": \"0\"")
    );
    assert!(replay.contains("\"retired_files_this_run\": \"0\""));
    assert!(replay.contains("\"reclaimed_preparation_journal_bytes_this_run\": \"0\""));
    assert!(!invoke("10000", Some("position-store")).status.success());
    let packed = good(run(
        &[
            "tablebase",
            "pack-mutable-shards",
            workspace.join("source.r818md").to_str().unwrap(),
            "--output",
            "runner-proof.pack",
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--sort-mb",
            "1",
            "--scratch-mb",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(packed.contains("\"states\":\"94\""));
}

#[test]
fn native_retirement_commands_recheck_receipts_and_resume_each_process_exit() {
    for packed in [false, true] {
        let t = Temp::new();
        good(run(
            &[
                "tablebase",
                "build-mutable-shards",
                "source",
                "--size",
                "2",
                "--partition-bits",
                "1",
                "--census-only",
                "--cache-mb",
                "3",
                "--open-shards",
                "2",
                "--no-time-limit",
                "--json",
            ],
            &t,
        ));
        good(run(
            &[
                "tablebase",
                "prepare-mutable-stream",
                "source",
                "--output",
                "jobs",
                "--cache-mb",
                "3",
                "--open-shards",
                "2",
                "--shard-bits",
                "0",
                "--task-states",
                "1000",
                "--no-time-limit",
                "--json",
            ],
            &t,
        ));
        let list = std::fs::read_to_string(t.0.join("jobs/volumes.txt")).unwrap();
        let volume = t.0.join("jobs").join(list.trim());
        let input = if packed {
            volume
        } else {
            let b = std::fs::read(volume).unwrap();
            let index = u64::from_le_bytes(b[216..224].try_into().unwrap()) as usize;
            let at = u64::from_le_bytes(b[index..index + 8].try_into().unwrap()) as usize;
            let len = u64::from_le_bytes(b[index + 8..index + 16].try_into().unwrap()) as usize;
            let job = t.0.join("portable.job");
            std::fs::write(&job, &b[at..at + len]).unwrap();
            job
        };
        let result = t.0.join("result");
        good(run(
            &[
                "tablebase",
                if packed {
                    "solve-position-bundle"
                } else {
                    "solve-position-job"
                },
                input.to_str().unwrap(),
                "--output",
                result.to_str().unwrap(),
                "--cache-mb",
                "1",
                "--no-time-limit",
                "--json",
            ],
            &t,
        ));
        let retire = |extra: &[&str]| {
            let mut args = vec![
                "tablebase",
                if packed {
                    "retire-mutable-bundle"
                } else {
                    "retire-mutable-job"
                },
                "source",
                "--job",
                input.to_str().unwrap(),
                "--result",
                result.to_str().unwrap(),
                "--cache-mb",
                "3",
                "--open-shards",
                "2",
                "--no-time-limit",
                "--json",
            ];
            args.extend(extra);
            run(&args, &t)
        };
        assert!(!retire(&[]).status.success());
        good(run(
            &[
                "tablebase",
                if packed {
                    "ingest-mutable-bundle"
                } else {
                    "ingest-mutable-job"
                },
                "source",
                "--job",
                input.to_str().unwrap(),
                "--result",
                result.to_str().unwrap(),
                "--cache-mb",
                "3",
                "--open-shards",
                "2",
                "--apply-shards",
                "10000",
                "--no-time-limit",
                "--json",
            ],
            &t,
        ));
        let dry = good(retire(&["--dry-run"]));
        assert!(dry.contains("\"backend\":\"mutable-job-retirement-v1\""));
        assert!(dry.contains("\"marker_saved\":false"));
        let prepared = retire(&["--max-files", "0"]);
        assert!(!prepared.status.success());
        assert!(
            String::from_utf8(prepared.stdout)
                .unwrap()
                .contains("\"marker_saved\":true")
        );
        assert!(input.exists() && result.exists());
        let half = retire(&["--max-files", "1"]);
        assert!(!half.status.success());
        assert!(input.exists() && !result.exists());
        let done = good(retire(&[]));
        assert!(done.contains("\"complete\":true") && done.contains("\"removed_files\":1"));
        let replay = good(retire(&[]));
        assert!(replay.contains("\"removed_files\":0"));
        assert!(!input.exists() && !result.exists());
        good(run(
            &[
                "tablebase",
                "restart-mutable-solving",
                "source",
                "--cache-mb",
                "3",
                "--open-shards",
                "2",
                "--json",
            ],
            &t,
        ));
        assert!(!retire(&[]).status.success());
    }
}

#[test]
fn mutable_publication_commands_feed_standard_pack_catalog_and_search_commands() {
    let directory = Temp::new();
    good(run(
        &[
            "tablebase",
            "build-mutable-shards",
            "source",
            "--size",
            "2",
            "--partition-bits",
            "1",
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--apply-shards",
            "10000",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    let publish = |command: &str, output: &str, extra: &[&str]| {
        let mut args = vec![
            "tablebase",
            command,
            "source",
            "--output",
            output,
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--sort-mb",
            "1",
            "--scratch-mb",
            "1",
            "--merge-fan-in",
            "2",
            "--no-time-limit",
            "--json",
        ];
        args.extend_from_slice(extra);
        run(&args, &directory)
    };
    let packed = good(publish("pack-mutable-shards", "proof.r818gp", &[]));
    assert!(packed.contains("\"source_kind\":\"mutable-position-shards-v1\""));
    assert!(packed.contains("\"states\":\"94\""));
    good(run(
        &[
            "tablebase",
            "verify-pack",
            "proof.r818gp",
            "--cache-mb",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    let prefix = good(publish(
        "shard-mutable-store",
        "proof.r818gs",
        &["--shard-bits", "2", "--max-remaining", "3"],
    ));
    assert!(prefix.contains("\"source_root_covered\":false"));
    let complete = good(publish(
        "extend-mutable-shards",
        "proof.r818gs",
        &["--shard-bits", "2"],
    ));
    assert!(
        complete.contains("\"source_root_covered\":true") && complete.contains("\"states\":\"94\"")
    );
    assert!(!complete.contains("\"reused_states\":\"0\""));
    let noop = good(publish(
        "extend-mutable-shards",
        "proof.r818gs",
        &["--shard-bits", "2", "--max-work", "0", "--max-states", "0"],
    ));
    assert!(noop.contains("\"new_states\":\"0\"") && noop.contains("\"new_file_bytes\":0"));
    good(run(
        &[
            "tablebase",
            "verify-shards",
            "proof.r818gs",
            "--cache-mb",
            "1",
            "--open-parts",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    for (flag, path) in [
        ("--graph-pack", "proof.r818gp"),
        ("--graph-shards", "proof.r818gs"),
    ] {
        let analyzed = good(run(
            &[
                "analyze",
                "--size",
                "2",
                flag,
                path,
                "--tb-cache-mb",
                "1",
                "--shard-open-parts",
                "1",
                "--depth",
                "0",
                "--nodes",
                "1",
                "--tt-mb",
                "0",
                "--json",
            ],
            &directory,
        ));
        for expected in ["\"exact\":true", "\"future_margin\":2", "\"nodes\":1"] {
            assert!(analyzed.contains(expected), "{analyzed}");
        }
    }
    assert!(
        !publish("pack-mutable-shards", "source/control.r818db", &[])
            .status
            .success()
    );
    let status = good(run(
        &[
            "tablebase",
            "status-mutable-shards",
            "source",
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--json",
        ],
        &directory,
    ));
    assert!(status.contains("\"complete\":true") && status.contains("\"root_future_margin\":2"));
}

#[test]
fn mutable_shards_resume_across_processes_and_gate_exact_analysis_through_recovery() {
    let directory = Temp::new();
    let command = |name: &str, extra: &[&str]| {
        let mut args = vec![
            "tablebase",
            name,
            "native-shards",
            "--cache-mb",
            "3",
            "--open-shards",
            "2",
            "--json",
        ];
        args.extend_from_slice(extra);
        run(&args, &directory)
    };
    let analyze = || {
        run(
            &[
                "analyze",
                "--size",
                "2",
                "--mutable-shards",
                "native-shards",
                "--tb-cache-mb",
                "3",
                "--shard-open-parts",
                "2",
                "--depth",
                "0",
                "--nodes",
                "1",
                "--tt-mb",
                "0",
                "--json",
            ],
            &directory,
        )
    };
    let prepared = command(
        "build-mutable-shards",
        &[
            "--size",
            "2",
            "--partition-bits",
            "1",
            "--apply-shards",
            "0",
            "--no-time-limit",
        ],
    );
    assert!(!prepared.status.success());
    let prepared = String::from_utf8(prepared.stdout).unwrap();
    for expected in [
        "\"pending\":true",
        "\"expanded\":\"0\"",
        "\"states\":\"1\"",
        "\"checkpoint_retained\":true",
    ] {
        assert!(prepared.contains(expected), "{prepared}");
    }
    assert!(good(command("status-mutable-shards", &[])).contains("\"pending\":true"));
    assert!(!analyze().status.success());
    let complete = good(command(
        "build-mutable-shards",
        &["--apply-shards", "10000", "--no-time-limit"],
    ));
    for expected in [
        "\"complete\":true",
        "\"states\":\"94\"",
        "\"root_future_margin\":2",
        "\"pending\":false",
    ] {
        assert!(complete.contains(expected), "{complete}");
    }
    let analysis = good(analyze());
    for expected in ["\"exact\":true", "\"future_margin\":2", "\"nodes\":1"] {
        assert!(analysis.contains(expected), "{analysis}");
    }
    assert!(good(command("probe-mutable-shards", &[])).contains("\"value\":2"));
    assert!(
        !command("build-mutable-shards", &["--partition-bits", "2"])
            .status
            .success()
    );
    assert!(
        !run(
            &[
                "analyze",
                "--mutable-shards",
                "native-shards",
                "--position-store",
                "native-shards",
            ],
            &directory
        )
        .status
        .success()
    );
    let restarted = good(command("restart-mutable-solving", &[]));
    assert!(
        restarted.contains("\"solve_epoch\":\"1\"") && restarted.contains("\"phase\":\"solve\"")
    );
    assert!(!analyze().status.success());
    assert!(
        good(command(
            "build-mutable-shards",
            &["--apply-shards", "10000", "--no-time-limit"]
        ))
        .contains("\"complete\":true")
    );
    let verify = command(
        "verify-mutable-shards",
        &["--max-work", "0", "--no-time-limit"],
    );
    assert!(!verify.status.success());
    assert!(!analyze().status.success());
    let retained = good(command("restart-mutable-solving", &["--from-verified"]));
    assert!(retained.contains("\"solve_epoch\":\"2\""));
    assert!(
        good(command(
            "build-mutable-shards",
            &["--apply-shards", "10000", "--no-time-limit"]
        ))
        .contains("\"complete\":true")
    );
    assert!(good(analyze()).contains("\"future_margin\":2"));
}

#[test]
fn consumed_transport_retirement_is_opt_in_and_resumes_after_separate_process_exits() {
    for packed in [false, true] {
        let directory = Temp::new();
        good(run(
            &[
                "tablebase",
                "build-position-store",
                "source.r818db",
                "--size",
                "2",
                "--census-only",
                "--cache-mb",
                "1",
                "--no-time-limit",
            ],
            &directory,
        ));
        good(run(
            &[
                "tablebase",
                if packed {
                    "prepare-position-bundles"
                } else {
                    "prepare-position-jobs"
                },
                "source.r818db",
                "--output",
                "inputs",
                "--cache-mb",
                "1",
                "--no-time-limit",
            ],
            &directory,
        ));
        let listing = std::fs::read_to_string(directory.0.join("inputs").join(if packed {
            "volumes.txt"
        } else {
            "jobs.txt"
        }))
        .unwrap();
        let input = directory.0.join("inputs").join(listing.trim());
        let result = directory.0.join("result");
        good(run(
            &[
                "tablebase",
                if packed {
                    "solve-position-bundle"
                } else {
                    "solve-position-job"
                },
                input.to_str().unwrap(),
                "--output",
                result.to_str().unwrap(),
                "--cache-mb",
                "1",
                "--no-time-limit",
            ],
            &directory,
        ));
        let retire = |extra: &[&str]| {
            let mut args = vec![
                "tablebase",
                if packed {
                    "retire-position-bundle"
                } else {
                    "retire-position-job"
                },
                "source.r818db",
                "--job",
                input.to_str().unwrap(),
                "--result",
                result.to_str().unwrap(),
                "--cache-mb",
                "1",
                "--no-time-limit",
                "--json",
            ];
            args.extend_from_slice(extra);
            run(&args, &directory)
        };
        assert!(!retire(&[]).status.success());
        assert!(input.exists() && result.exists());
        good(run(
            &[
                "tablebase",
                if packed {
                    "ingest-position-bundle"
                } else {
                    "ingest-position-job"
                },
                "source.r818db",
                "--job",
                input.to_str().unwrap(),
                "--result",
                result.to_str().unwrap(),
                "--cache-mb",
                "1",
                "--no-time-limit",
            ],
            &directory,
        ));
        let dry = good(retire(&["--dry-run"]));
        assert!(dry.contains("\"eligible\":true") && dry.contains("\"marker_saved\":false"));
        let prepared = retire(&["--max-files", "0"]);
        assert!(!prepared.status.success());
        let prepared = String::from_utf8(prepared.stdout).unwrap();
        assert!(prepared.contains("\"checkpoint_retained\":true"));
        assert!(input.exists() && result.exists());
        let half = retire(&["--max-files", "1"]);
        assert!(!half.status.success());
        assert!(
            String::from_utf8(half.stdout)
                .unwrap()
                .contains("\"removed_files\":1")
        );
        assert!(input.exists() && !result.exists());
        let complete = good(retire(&[]));
        assert!(complete.contains("\"complete\":true"));
        assert!(!input.exists() && !result.exists());
        let replay = good(retire(&[]));
        assert!(replay.contains("\"removed_files\":0"));
        let status = good(run(
            &[
                "tablebase",
                "status-position-store",
                "source.r818db",
                "--cache-mb",
                "1",
                "--json",
            ],
            &directory,
        ));
        assert!(status.contains("\"phase\":\"solve\""));
        assert!(status.contains("\"solved\":\"1\"") && status.contains("\"verified\":\"0\""));
    }
}

#[test]
fn portable_jobs_run_in_separate_processes_with_the_source_locked() {
    use shark_store::{
        OpenLimits, Phase, PositionStore, WorkLimits, pack::sharded::ShardExportOptions,
        positions::jobs::JobExportOptions,
    };
    let directory = Temp::new();
    let census = good(run(
        &[
            "tablebase",
            "build-position-store",
            "source.r818db",
            "--size",
            "2",
            "--census-only",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(census.contains("\"phase\":\"solve\""));
    assert!(census.contains("\"solved\":\"0\""));
    assert!(census.contains("\"stop\":\"phase_boundary\""));
    let prepared = good(run(
        &[
            "tablebase",
            "prepare-position-jobs",
            "source.r818db",
            "--output",
            "terminal",
            "--shard-bits",
            "0",
            "--task-states",
            "1",
            "--cache-mb",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(prepared.contains("\"layer\":0"));
    let relative = std::fs::read_to_string(directory.0.join("terminal/jobs.txt")).unwrap();
    let terminal = directory.0.join("terminal").join(relative.trim());
    good(run(
        &[
            "tablebase",
            "solve-position-job",
            terminal.to_str().unwrap(),
            "--output",
            "terminal-result",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    let ingested = good(run(
        &[
            "tablebase",
            "ingest-position-job",
            "source.r818db",
            "--job",
            terminal.to_str().unwrap(),
            "--result",
            "terminal-result",
            "--batch-states",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(ingested.contains("\"job_complete\":true"));
    assert!(ingested.contains("\"source_verified\":false"));
    let limits = WorkLimits {
        time: None,
        work: 10000,
        states: 10000,
        transitions: 500000,
        ..Default::default()
    };
    let source = PositionStore::open(
        directory.0.join("source.r818db"),
        OpenLimits {
            cache_bytes: 1 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    let mut step = 0;
    let mut saw_parallel = false;
    while source.status().unwrap().phase == Phase::Solve {
        let package = directory.0.join(format!("jobs-{step}"));
        let r = source
            .export_jobs(
                &package,
                JobExportOptions {
                    partition_bits: 0,
                    task_states: 1,
                    work: limits.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut shards = ShardExportOptions {
            partition_bits: 0,
            ..Default::default()
        };
        shards.pack.work = limits.clone();
        shards.pack.max_remaining = Some(r.layer - 1);
        let inputs = directory.0.join("lower.r818gs");
        source.export_shards(&inputs, shards).unwrap();
        let jobs = std::fs::read_to_string(package.join("jobs.txt"))
            .unwrap()
            .lines()
            .map(|s| package.join(s))
            .collect::<Vec<_>>();
        let results = (0..jobs.len())
            .map(|i| directory.0.join(format!("result-{step}-{i}")))
            .collect::<Vec<_>>();
        for first in (0..jobs.len()).step_by(2) {
            let last = (first + 2).min(jobs.len());
            saw_parallel |= last - first == 2;
            let children = (first..last)
                .map(|i| {
                    Command::new(env!("CARGO_BIN_EXE_shark"))
                        .args([
                            "tablebase",
                            "solve-position-job",
                            jobs[i].to_str().unwrap(),
                            "--graph-shards",
                            inputs.to_str().unwrap(),
                            "--output",
                            results[i].to_str().unwrap(),
                            "--cache-mb",
                            "1",
                            "--open-parts",
                            "1",
                            "--no-time-limit",
                            "--json",
                        ])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap()
                })
                .collect::<Vec<_>>();
            for child in children {
                assert!(good(child.wait_with_output().unwrap()).contains("\"saved\":true"));
            }
        }
        for (job, result) in jobs.iter().zip(&results) {
            assert!(
                source
                    .ingest_job(job, result, limits.clone())
                    .unwrap()
                    .complete()
            );
        }
        step += 1;
        assert!(step <= 12);
    }
    assert!(saw_parallel);
    assert_eq!(source.status().unwrap().phase, Phase::Verify);
    drop(source);
    let verified = good(run(
        &[
            "tablebase",
            "build-position-store",
            "source.r818db",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(verified.contains("\"complete\":true"));
    assert!(verified.contains("\"root_future_margin\":2"));
    let exact = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--position-store",
            "source.r818db",
            "--nodes",
            "1",
            "--depth",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(exact.contains("\"exact\":true"));
    assert!(exact.contains("\"future_margin\":2"));
}

fn coordinate(workspace: &Path, work: &str, snapshot: Option<&Path>) -> Output {
    coordinate_retiring(workspace, work, snapshot, false)
}
fn coordinate_retiring(
    workspace: &Path,
    work: &str,
    snapshot: Option<&Path>,
    retire: bool,
) -> Output {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/graph_workers.py");
    let mut command = Command::new("python3");
    command.arg(&script).args([
        "--work-dir",
        workspace.to_str().unwrap(),
        "--binary",
        env!("CARGO_BIN_EXE_shark"),
        "--size",
        "2",
        "--max-work",
        work,
        "--max-seconds",
        "30",
        "--step-time-ms",
        "5000",
        "--workers",
        "2",
        "--cache-mb",
        "1",
        "--open-parts",
        "1",
        "--shard-bits",
        "2",
        "--task-states",
        "3",
        "--job-layout",
        "files",
        "--scratch-mb",
        "1",
        "--sort-mb",
        "1",
        "--max-artifact-mb",
        "16",
    ]);
    if let Some(path) = snapshot {
        command.arg("--reuse-snapshot").arg(path);
    }
    if retire {
        command.arg("--retire-jobs");
    }
    command.output().unwrap()
}

#[test]
fn bounded_local_coordinator_resumes_a_work_checkpoint_without_recomputing_completed_jobs() {
    let directory = Temp::new();
    let workspace = directory.0.join("coordinator");
    let stopped = coordinate(&workspace, "1", None);
    assert!(!stopped.status.success());
    let report = String::from_utf8(stopped.stdout).unwrap();
    assert!(report.contains("\"checkpoints_retained\": true"));
    assert!(workspace.join("source.r818db").exists());
    let completed = good(coordinate_retiring(&workspace, "10000", None, true));
    assert!(completed.contains("\"complete\": true"));
    assert!(completed.contains("\"root_future_margin\": 2"));
    assert!(completed.contains("\"applied_states_this_run\": \"94\""));
    assert!(completed.contains("\"retire_jobs\": true"));
    assert!(!completed.contains("\"retired_files_this_run\": \"0\""));
    let catalog = workspace.join("lower.r818gs");
    assert_eq!(&std::fs::read(&catalog).unwrap()[..8], b"R818GC02");
    let status = good(run(
        &[
            "tablebase",
            "status-shards",
            catalog.to_str().unwrap(),
            "--json",
        ],
        &directory,
    ));
    assert!(status.contains("\"backend\":\"graph-shards-v2\""));
    let probe = good(run(
        &[
            "tablebase",
            "probe-shards",
            catalog.to_str().unwrap(),
            "--json",
        ],
        &directory,
    ));
    assert!(probe.contains("\"backend\":\"graph-shards-v2\""));
    good(run(
        &[
            "tablebase",
            "verify-shards",
            catalog.to_str().unwrap(),
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    let replay = good(coordinate(&workspace, "10000", None));
    assert!(replay.contains("\"layers_this_run\": []"));
    assert!(replay.contains("\"observed_worker_states_this_run\": \"0\""));
    assert!(replay.contains("\"applied_states_this_run\": \"0\""));
}

#[test]
fn coordinator_recovers_in_fenced_epochs_and_reuses_an_immutable_snapshot() {
    use shark_store::{OpenLimits, Phase, PositionStore, Stop, WorkLimits};
    let directory = Temp::new();
    let workspace = directory.0.join("recovery");
    good(coordinate(&workspace, "10000", None));
    let db = workspace.join("source.r818db");
    let catalog = workspace.join("lower.r818gs");
    let catalog_bytes = std::fs::read(&catalog).unwrap();
    let relative = std::fs::read_to_string(workspace.join("layer-12/jobs.txt")).unwrap();
    let old_job = workspace.join("layer-12").join(relative.trim());
    let old_result = workspace
        .join("results-layer-12")
        .join(relative.trim())
        .with_extension("r818result");
    let old_job_bytes = std::fs::read(&old_job).unwrap();
    let restart = |from_verified: bool| {
        let mut arguments = vec![
            "tablebase",
            "restart-position-solving",
            db.to_str().unwrap(),
            "--cache-mb",
            "1",
            "--json",
        ];
        if from_verified {
            arguments.push("--from-verified");
        }
        run(&arguments, &directory)
    };
    assert!(!restart(true).status.success());
    let reset = good(restart(false));
    assert!(reset.contains("\"solve_epoch\":\"1\""));
    assert!(reset.contains("\"expanded\":\"94\""));
    assert!(reset.contains("\"solved\":\"0\""));
    assert!(reset.contains("\"recomputing\":true"));
    let stale = run(
        &[
            "tablebase",
            "ingest-position-job",
            db.to_str().unwrap(),
            "--job",
            old_job.to_str().unwrap(),
            "--result",
            old_result.to_str().unwrap(),
        ],
        &directory,
    );
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale solve epoch"));
    let open = OpenLimits {
        cache_bytes: 1 << 20,
        ..Default::default()
    };
    let work = WorkLimits {
        time: None,
        states: 1000,
        work: 1000,
        batch_states: 1,
        ..Default::default()
    };
    let source = PositionStore::open(&db, open).unwrap();
    let terminal = source
        .run(WorkLimits {
            work: 1,
            ..work.clone()
        })
        .unwrap();
    assert_eq!(terminal.stopped, Stop::WorkBudget);
    assert_eq!(terminal.status.solved, 1);
    drop(source);
    let resumed = good(coordinate(&workspace, "10000", Some(&catalog)));
    assert!(resumed.contains("\"solve_epoch\": \"1\""));
    assert!(resumed.contains("\"applied_states_this_run\": \"93\""));
    assert!(resumed.contains("\"root_future_margin\": 2"));
    assert!(!resumed.contains("\"reused_snapshot_layers_this_run\": []"));
    assert_eq!(std::fs::read(&catalog).unwrap(), catalog_bytes);
    assert_eq!(std::fs::read(&old_job).unwrap(), old_job_bytes);
    let epoch1 = workspace.join("epoch-0000000000000001");
    assert!(!epoch1.join("lower.r818gs").exists());
    let relative = std::fs::read_to_string(epoch1.join("layer-12/jobs.txt")).unwrap();
    let header = std::fs::read(epoch1.join("layer-12").join(relative.trim())).unwrap();
    assert_eq!(&header[..8], b"R818WJ02");
    assert_eq!(&header[16..24], b"R818PX02");
    assert_eq!(u64::from_le_bytes(header[248..256].try_into().unwrap()), 1);
    let source = PositionStore::open(&db, open).unwrap();
    source.restart_verification().unwrap();
    let verified = source
        .run(WorkLimits {
            work: 89,
            ..work.clone()
        })
        .unwrap();
    assert_eq!(verified.status.phase, Phase::Verify);
    assert_eq!(verified.status.verified, 89);
    drop(source);
    let reset = good(restart(true));
    assert!(reset.contains("\"solve_epoch\":\"2\""));
    assert!(reset.contains("\"reused_verified_prefix\":\"89\""));
    let recovered = good(coordinate(&workspace, "10000", Some(&catalog)));
    assert!(recovered.contains("\"solve_epoch\": \"2\""));
    assert!(recovered.contains("\"applied_states_this_run\": \"5\""));
    assert!(recovered.contains("\"expanded\": \"94\""));
    assert!(recovered.contains("\"root_future_margin\": 2"));
    assert_eq!(std::fs::read(&catalog).unwrap(), catalog_bytes);
    let replay = good(coordinate(&workspace, "10000", Some(&catalog)));
    assert!(replay.contains("\"layers_this_run\": []"));
    assert!(replay.contains("\"applied_states_this_run\": \"0\""));
}

#[test]
fn packed_coordinator_resumes_worker_and_ingestion_quotas_without_per_task_files() {
    use shark_engine::{BoardSize, topology::capture::Normalization};
    use shark_store::{OpenLimits, PositionStore, WorkLimits};
    let directory = Temp::new();
    let workspace = directory.0.join("packed");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(
        workspace.join("coordinator.json"),
        "{\"size\":2,\"drawn\":\"0\"}\n",
    )
    .unwrap();
    let db = workspace.join("source.r818db");
    let source = PositionStore::create(
        &db,
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        OpenLimits {
            cache_bytes: 1 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    source
        .census(WorkLimits {
            time: None,
            ..Default::default()
        })
        .unwrap();
    drop(source);
    // One-row preparation and two-row worker/ingestion quotas spawn hundreds
    // of processes. This checks checkpoint semantics, not debug throughput.
    let deadline = if cfg!(debug_assertions) { "120" } else { "30" };
    let invoke = |snapshot: bool, retire: bool| {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/graph_workers.py");
        let mut c = Command::new("python3");
        c.arg(script).args([
            "--work-dir",
            workspace.to_str().unwrap(),
            "--binary",
            env!("CARGO_BIN_EXE_shark"),
            "--max-work",
            "10000",
            "--worker-work",
            "2",
            "--ingest-work",
            "2",
            "--prepare-work",
            "1",
            "--max-seconds",
            deadline,
            "--step-time-ms",
            "5000",
            "--workers",
            "2",
            "--cache-mb",
            "1",
            "--open-parts",
            "1",
            "--task-states",
            "1000",
            "--shard-bits",
            "2",
            "--bundle-mb",
            "1",
            "--index-scratch-mb",
            "1",
            "--max-result-data-mb",
            "1",
            "--sort-mb",
            "1",
            "--scratch-mb",
            "1",
            "--max-artifact-mb",
            "16",
        ]);
        if snapshot {
            c.arg("--reuse-snapshot")
                .arg(workspace.join("lower.r818gs"));
        }
        if retire {
            c.arg("--retire-jobs");
        }
        c.output().unwrap()
    };
    let report = good(invoke(false, false));
    assert!(report.contains("\"complete\": true"));
    assert!(report.contains("\"applied_states_this_run\": \"94\""));
    assert!(report.contains("\"solve-position-bundle\""));
    assert!(report.contains("\"ingest-position-bundle\""));
    assert!(report.contains("\"prepare-position-stream\""));
    assert!(report.contains("\"prepared_states_this_run\": \"94\""));
    assert!(report.contains("\"root_future_margin\": 2"));
    let mut volumes = 0;
    let mut tasks = 0;
    for layer in std::fs::read_dir(&workspace).unwrap() {
        let path = layer.unwrap().path();
        if !path.is_dir()
            || !path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("layer-")
        {
            continue;
        }
        assert!(!path.join("jobs.txt").exists());
        for name in std::fs::read_to_string(path.join("volumes.txt"))
            .unwrap()
            .lines()
        {
            let info = shark_store::positions::jobs::bundle_info(path.join(name), 256).unwrap();
            volumes += 1;
            tasks += info.jobs;
            assert!(
                workspace
                    .join(format!(
                        "results-{}",
                        path.file_name().unwrap().to_str().unwrap()
                    ))
                    .join(Path::new(name).with_extension("r818resultdb"))
                    .exists()
            );
        }
    }
    assert_eq!(volumes, 12);
    assert!(tasks > volumes);
    let replay = good(invoke(false, false));
    assert!(replay.contains("\"layers_this_run\": []"));
    assert!(replay.contains("\"observed_worker_states_this_run\": \"0\""));
    let cleanup = good(invoke(false, true));
    assert!(cleanup.contains("\"complete\": true"));
    assert!(cleanup.contains("\"retired_files_this_run\": \"24\""));
    assert!(cleanup.contains("\"observed_worker_states_this_run\": \"0\""));
    let cleanup_replay = good(invoke(false, true));
    assert!(cleanup_replay.contains("\"retired_files_this_run\": \"0\""));
    good(run(
        &[
            "tablebase",
            "restart-position-solving",
            db.to_str().unwrap(),
            "--json",
        ],
        &directory,
    ));
    let recovered = good(invoke(true, true));
    assert!(recovered.contains("\"solve_epoch\": \"1\""));
    assert!(recovered.contains("\"applied_states_this_run\": \"94\""));
    assert!(recovered.contains("\"retired_files_this_run\": \"24\""));
    assert!(
        workspace
            .join("epoch-0000000000000001/layer-12/volumes.txt")
            .exists()
    );
    assert!(
        !run(
            &[
                "tablebase",
                "ingest-position-bundle",
                db.to_str().unwrap(),
                "--job",
                workspace
                    .join("layer-00/0000000000000000.r818jobs")
                    .to_str()
                    .unwrap(),
                "--result",
                workspace
                    .join("results-layer-00/0000000000000000.r818resultdb")
                    .to_str()
                    .unwrap()
            ],
            &directory
        )
        .status
        .success()
    );
}

#[test]
fn compact_position_store_build_resume_verify_and_search_are_end_to_end() {
    let directory = Temp::new();
    let stopped = run(
        &[
            "tablebase",
            "build-position-store",
            "small.r818db",
            "--size",
            "2",
            "--max-work",
            "5",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    );
    assert!(!stopped.status.success());
    let json = String::from_utf8(stopped.stdout).unwrap();
    assert!(json.contains("\"backend\":\"position-store-v1\""));
    assert!(json.contains("\"stop\":\"work_budget\""));
    let unfinished = run(
        &[
            "analyze",
            "--size",
            "2",
            "--position-store",
            "small.r818db",
            "--depth",
            "0",
        ],
        &directory,
    );
    assert!(!unfinished.status.success());
    let built = good(run(
        &[
            "tablebase",
            "build-position-store",
            "small.r818db",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(built.contains("\"states\":\"94\""));
    assert!(built.contains("\"root_future_margin\":2"));
    let mismatched = run(
        &[
            "tablebase",
            "build-position-store",
            "small.r818db",
            "--size",
            "1",
        ],
        &directory,
    );
    assert!(!mismatched.status.success());
    let status = good(run(
        &[
            "tablebase",
            "status-position-store",
            "small.r818db",
            "--json",
        ],
        &directory,
    ));
    assert!(status.contains("\"complete\":true"));
    let probe = good(run(
        &[
            "tablebase",
            "probe-position-store",
            "small.r818db",
            "--json",
        ],
        &directory,
    ));
    assert!(probe.contains("\"future_margin\":2"));
    let analysis = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--position-store",
            "small.r818db",
            "--tb-cache-mb",
            "1",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--tt-mb",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(analysis.contains("\"exact\":true"));
    assert!(analysis.contains("\"future_margin\":2"));
    let verified = good(run(
        &[
            "tablebase",
            "verify-position-store",
            "small.r818db",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(verified.contains("\"committed_work\":\"94\""));
    assert!(
        !run(
            &[
                "analyze",
                "--position-store",
                "small.r818db",
                "--graph-store",
                "small.r818db"
            ],
            &directory
        )
        .status
        .success()
    );
}

#[test]
fn position_store_publication_produces_standard_packs_and_rejects_invalid_sort_limits() {
    let directory = Temp::new();
    good(run(
        &[
            "tablebase",
            "build-position-store",
            "source.r818db",
            "--size",
            "2",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    let exported = good(run(
        &[
            "tablebase",
            "pack-position-store",
            "source.r818db",
            "--output",
            "published.r818gp",
            "--sort-mb",
            "1",
            "--scratch-mb",
            "1",
            "--merge-fan-in",
            "2",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert_eq!(exported.lines().count(), 1);
    assert!(exported.contains("\"source_kind\":\"position-store-v1\""));
    assert!(exported.contains("\"sort_initial_runs\":\"1\""));
    let verified = good(run(
        &[
            "tablebase",
            "verify-pack",
            "published.r818gp",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(verified.contains("\"states\":\"94\""));
    let analysis = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--graph-pack",
            "published.r818gp",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(analysis.contains("\"exact\":true"));
    assert!(analysis.contains("\"future_margin\":2"));
    let original = std::fs::read(directory.0.join("published.r818gp")).unwrap();
    for (flag, value) in [
        ("--sort-mb", "0"),
        ("--sort-mb", "1025"),
        ("--scratch-mb", "0"),
        ("--merge-fan-in", "1"),
        ("--merge-fan-in", "65"),
        ("--max-work", "1"),
    ] {
        assert!(
            !run(
                &[
                    "tablebase",
                    "pack-position-store",
                    "source.r818db",
                    "--output",
                    "published.r818gp",
                    flag,
                    value
                ],
                &directory
            )
            .status
            .success()
        );
        assert_eq!(
            std::fs::read(directory.0.join("published.r818gp")).unwrap(),
            original
        );
    }
    assert!(
        !run(
            &[
                "tablebase",
                "pack-store",
                "source.r818db",
                "--output",
                "published.r818gp",
                "--sort-mb",
                "1"
            ],
            &directory
        )
        .status
        .success()
    );
}

#[test]
fn physical_shard_export_verification_queries_and_analysis_are_end_to_end() {
    let directory = Temp::new();
    good(run(
        &[
            "tablebase",
            "build-position-store",
            "source.r818db",
            "--size",
            "2",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    let export = good(run(
        &[
            "tablebase",
            "shard-position-store",
            "source.r818db",
            "--output",
            "table.r818gs",
            "--shard-bits",
            "1",
            "--cache-mb",
            "1",
            "--sort-mb",
            "1",
            "--scratch-mb",
            "1",
            "--max-artifact-mb",
            "1",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert_eq!(export.lines().count(), 1);
    assert!(export.contains("\"states\":\"94\""));
    let verified = good(run(
        &[
            "tablebase",
            "verify-shards",
            "table.r818gs",
            "--cache-mb",
            "1",
            "--open-parts",
            "2",
            "--no-time-limit",
            "--json",
        ],
        &directory,
    ));
    assert!(verified.contains("\"bellman_verified\":true"));
    assert!(verified.contains("\"root_future_margin\":2"));
    let status = good(run(
        &[
            "tablebase",
            "status-shards",
            "table.r818gs",
            "--cache-mb",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(status.contains("\"source_root_covered\":true"));
    let probe = good(run(
        &[
            "tablebase",
            "probe-shards",
            "table.r818gs",
            "--size",
            "2",
            "--drawn",
            "fff",
            "--json",
        ],
        &directory,
    ));
    assert!(probe.contains("\"future_margin\":0"));
    let analyzed = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--graph-shards",
            "table.r818gs",
            "--tb-cache-mb",
            "1",
            "--shard-open-parts",
            "2",
            "--tt-mb",
            "0",
            "--nodes",
            "1",
            "--depth",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(analyzed.contains("\"exact\":true"));
    assert!(analyzed.contains("\"future_margin\":2"));
    assert!(
        !run(
            &[
                "analyze",
                "--graph-shards",
                "table.r818gs",
                "--graph-pack",
                "unused"
            ],
            &directory
        )
        .status
        .success()
    );
    let before = std::fs::read(directory.0.join("table.r818gs")).unwrap();
    for (flag, value) in [
        ("--shard-bits", "17"),
        ("--max-artifact-mb", "0"),
        ("--max-part-states", "1"),
        ("--max-work", "1"),
    ] {
        assert!(
            !run(
                &[
                    "tablebase",
                    "shard-position-store",
                    "source.r818db",
                    "--output",
                    "table.r818gs",
                    flag,
                    value
                ],
                &directory
            )
            .status
            .success()
        );
        assert_eq!(
            std::fs::read(directory.0.join("table.r818gs")).unwrap(),
            before
        );
    }
}

#[test]
fn interactive_play_keeps_the_verified_graph_table_across_hints_and_board_changes() {
    let directory = Temp::new();
    good(run(
        &[
            "tablebase",
            "census",
            "--size",
            "2",
            "--output",
            "small.r818gt",
        ],
        &directory,
    ));
    let mut child = Command::new(env!("CARGO_BIN_EXE_shark"))
        .args([
            "play",
            "--size",
            "2",
            "--human",
            "both",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--reduced-table",
            "small.r818gt",
        ])
        .current_dir(&directory.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut prompt = Vec::new();
    output.read_until(b'>', &mut prompt).unwrap();
    assert!(String::from_utf8(prompt).unwrap().contains("shark>"));
    // The table has been validated before the prompt. Later hints and new
    // board sizes must use the retained immutable table, without reopening it.
    std::fs::remove_file(directory.0.join("small.r818gt")).unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"hint\nAB\nhint\nnew 1\nnew 2\nhint\nquit\n")
        .unwrap();
    let mut text = String::new();
    output.read_to_string(&mut text).unwrap();
    let finished = child.wait_with_output().unwrap();
    assert!(finished.status.success());
    assert!(
        finished.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    assert_eq!(text.matches("(exact)").count(), 3);
}

#[test]
fn graph_census_verification_and_universal_search_are_end_to_end() {
    let directory = Temp::new();
    let built = good(run(
        &[
            "tablebase",
            "census",
            "--size",
            "2",
            "--output",
            "small.r818gt",
            "--json",
        ],
        &directory,
    ));
    assert!(built.contains("\"complete\":true"));
    assert!(built.contains("\"states\":192"));
    assert!(built.contains("\"root_future_margin\":2"));
    assert!(built.contains("\"packed_bytes\":1349"));
    assert!(built.contains("\"saved\":true"));
    let verified = good(run(
        &["tablebase", "verify-graph", "small.r818gt", "--json"],
        &directory,
    ));
    assert!(verified.contains("\"bellman_verified\":true"));
    let analyzed = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--reduced-table",
            "small.r818gt",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(analyzed.contains("\"exact\":true"));
    assert!(analyzed.contains("\"future_margin\":2"));
    assert!(analyzed.contains("\"reduced_hits\":1"));
    assert!(analyzed.contains("\"nodes\":1"));

    let mut game = shark_engine::Game::new(shark_engine::BoardSize::FIVE);
    for mv in game.position().legal_moves().collect::<Vec<_>>() {
        if mv.index(game.position().size()).unwrap() >= 2 {
            game.play(mv).unwrap();
        }
    }
    std::fs::write(directory.0.join("late5.r818"), game.to_record()).unwrap();
    let larger = good(run(
        &[
            "analyze",
            "--load",
            "late5.r818",
            "--reduced-table",
            "small.r818gt",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(larger.contains("\"exact\":true"));
    assert!(larger.contains("\"reduced_hits\":1"));
    assert!(larger.contains("\"future_margin\":2"));
    let from_record = good(run(
        &["tablebase", "census", "--load", "late5.r818", "--json"],
        &directory,
    ));
    assert!(from_record.contains("\"complete\":true"));
    assert!(from_record.contains("\"root_future_margin\":2"));

    let original = std::fs::read(directory.0.join("small.r818gt")).unwrap();
    let partial = run(
        &[
            "tablebase",
            "census",
            "--size",
            "5",
            "--max-states",
            "1",
            "--output",
            "small.r818gt",
            "--json",
        ],
        &directory,
    );
    assert!(!partial.status.success());
    assert!(
        String::from_utf8(partial.stdout)
            .unwrap()
            .contains("\"saved\":false")
    );
    assert_eq!(
        std::fs::read(directory.0.join("small.r818gt")).unwrap(),
        original
    );
    for args in [
        vec![
            "tablebase",
            "verify-graph",
            "small.r818gt",
            "--max-states",
            "1",
        ],
        vec![
            "tablebase",
            "verify-graph",
            "small.r818gt",
            "--max-bytes",
            "100",
        ],
        vec![
            "tablebase",
            "verify-graph",
            "small.r818gt",
            "--max-transitions",
            "0",
        ],
        vec!["tablebase", "census", "--size", "2", "--drawn", "1000"],
        vec!["tablebase", "census", "--size", "2", "--load", "late5.r818"],
    ] {
        assert!(
            !run(&args, &directory).status.success(),
            "accepted {args:?}"
        );
    }
    let mut corrupt = original;
    corrupt[80] ^= 1;
    std::fs::write(directory.0.join("small.r818gt"), corrupt).unwrap();
    let rejected = run(
        &[
            "analyze",
            "--size",
            "2",
            "--reduced-table",
            "small.r818gt",
            "--nodes",
            "1",
            "--json",
        ],
        &directory,
    );
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
}

#[test]
fn normalized_graph_files_and_default_prefix_search_work_through_the_cli() {
    let directory = Temp::new();
    let built = good(run(
        &[
            "tablebase",
            "census",
            "--size",
            "2",
            "--capture-prefixes",
            "--output",
            "prefix.r818gt",
            "--json",
        ],
        &directory,
    ));
    for expected in [
        "\"backend\":\"graph-prefix-v1\"",
        "\"complete\":true",
        "\"states\":94",
        "\"root_future_margin\":2",
        "\"packed_bytes\":692",
        "\"saved\":true",
    ] {
        assert!(built.contains(expected), "{built}");
    }
    let verified = good(run(
        &["tablebase", "verify-graph", "prefix.r818gt", "--json"],
        &directory,
    ));
    assert!(verified.contains("\"backend\":\"graph-prefix-v1\""));
    assert!(verified.contains("\"bellman_verified\":true"));
    let analyzed = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--reduced-table",
            "prefix.r818gt",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--json",
        ],
        &directory,
    ));
    for expected in [
        "\"exact\":true",
        "\"future_margin\":2",
        "\"reduced_hits\":1",
        "\"nodes\":1",
    ] {
        assert!(analyzed.contains(expected), "{analyzed}");
    }

    let size = shark_engine::BoardSize::FIVE;
    let remaining = 0x0430_000f_9080_0000u64;
    let mut game = shark_engine::Game::new(size);
    for mv in game.position().legal_moves().collect::<Vec<_>>() {
        if remaining & (1 << mv.index(size).unwrap()) == 0 {
            game.play(mv).unwrap();
        }
    }
    std::fs::write(directory.0.join("junction.r818"), game.to_record()).unwrap();
    let with_prefix = good(run(
        &[
            "analyze",
            "--load",
            "junction.r818",
            "--depth",
            "0",
            "--nodes",
            "2",
            "--json",
        ],
        &directory,
    ));
    for expected in [
        "\"exact\":true",
        "\"future_margin\":5",
        "\"prefix_hits\":1",
        "\"prefix_boxes\":4",
    ] {
        assert!(with_prefix.contains(expected), "{with_prefix}");
    }
    let plain = good(run(
        &[
            "analyze",
            "--load",
            "junction.r818",
            "--depth",
            "0",
            "--nodes",
            "2",
            "--no-capture-prefixes",
            "--json",
        ],
        &directory,
    ));
    assert!(plain.contains("\"exact\":false"));
    assert!(plain.contains("\"prefix_hits\":0"));

    let root = good(run(
        &[
            "tablebase",
            "census",
            "--load",
            "junction.r818",
            "--capture-prefixes",
            "--json",
        ],
        &directory,
    ));
    assert!(root.contains("\"root_prefix_captures\":4"));
    assert!(root.contains("\"root_future_margin\":5"));
    let original = std::fs::read(directory.0.join("prefix.r818gt")).unwrap();
    let failed = run(
        &[
            "tablebase",
            "census",
            "--capture-prefixes",
            "--size",
            "5",
            "--max-states",
            "1",
            "--output",
            "prefix.r818gt",
            "--json",
        ],
        &directory,
    );
    assert!(!failed.status.success());
    assert_eq!(
        std::fs::read(directory.0.join("prefix.r818gt")).unwrap(),
        original
    );
    assert!(
        !run(
            &[
                "tablebase",
                "verify-graph",
                "prefix.r818gt",
                "--capture-prefixes"
            ],
            &directory,
        )
        .status
        .success()
    );
    let mut corrupt = original;
    corrupt[14] = 0;
    std::fs::write(directory.0.join("prefix.r818gt"), corrupt).unwrap();
    assert!(
        !run(
            &[
                "analyze",
                "--size",
                "2",
                "--reduced-table",
                "prefix.r818gt",
                "--json"
            ],
            &directory,
        )
        .status
        .success()
    );
}

#[test]
fn transactional_graph_store_checkpoints_verify_and_supply_terminal_analysis() {
    let directory = Temp::new();
    let partial = run(
        &[
            "tablebase",
            "build-store",
            "graphs.r818db",
            "--size",
            "2",
            "--cache-mb",
            "1",
            "--max-work",
            "1",
            "--json",
        ],
        &directory,
    );
    assert!(!partial.status.success());
    let text = String::from_utf8(partial.stdout).unwrap();
    for expected in [
        "\"phase\":\"census\"",
        "\"complete\":false",
        "\"expanded\":\"1\"",
        "\"root_future_margin\":null",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(
        !run(
            &[
                "analyze",
                "--size",
                "2",
                "--graph-store",
                "graphs.r818db",
                "--json"
            ],
            &directory
        )
        .status
        .success()
    );
    assert!(
        !run(
            &["tablebase", "build-store", "graphs.r818db", "--size", "1"],
            &directory
        )
        .status
        .success()
    );
    assert!(
        !run(
            &[
                "tablebase",
                "build-store",
                "graphs.r818db",
                "--plain-graphs"
            ],
            &directory
        )
        .status
        .success()
    );
    let complete = good(run(
        &[
            "tablebase",
            "build-store",
            "graphs.r818db",
            "--cache-mb",
            "1",
            "--max-work",
            "1000",
            "--json",
        ],
        &directory,
    ));
    for expected in [
        "\"complete\":true",
        "\"states\":\"94\"",
        "\"verified\":\"94\"",
        "\"root_future_margin\":2",
    ] {
        assert!(complete.contains(expected), "{complete}");
    }
    let probe = good(run(
        &["tablebase", "probe-store", "graphs.r818db", "--json"],
        &directory,
    ));
    assert!(probe.contains("\"covered\":true"));
    assert!(probe.contains("\"future_margin\":2"));
    let analyzed = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--graph-store",
            "graphs.r818db",
            "--tb-cache-mb",
            "1",
            "--depth",
            "0",
            "--nodes",
            "1",
            "--json",
        ],
        &directory,
    ));
    for expected in [
        "\"exact\":true",
        "\"future_margin\":2",
        "\"nodes\":1",
        "\"reduced_hits\":1",
    ] {
        assert!(analyzed.contains(expected), "{analyzed}");
    }
    let partial_verify = run(
        &[
            "tablebase",
            "verify-store",
            "graphs.r818db",
            "--max-work",
            "2",
            "--json",
        ],
        &directory,
    );
    assert!(!partial_verify.status.success());
    assert!(
        String::from_utf8(partial_verify.stdout)
            .unwrap()
            .contains("\"verified\":\"2\"")
    );
    let status = good(run(
        &["tablebase", "status-store", "graphs.r818db", "--json"],
        &directory,
    ));
    assert!(status.contains("\"phase\":\"verify\""));
    assert!(status.contains("\"root_future_margin\":null"));
    assert!(
        !run(
            &["analyze", "--graph-store", "graphs.r818db", "--json"],
            &directory
        )
        .status
        .success()
    );
    let reverified = good(run(
        &[
            "tablebase",
            "verify-store",
            "graphs.r818db",
            "--max-work",
            "1000",
            "--json",
        ],
        &directory,
    ));
    assert!(reverified.contains("\"complete\":true"));
    for args in [
        vec![
            "tablebase",
            "status-store",
            "graphs.r818db",
            "--max-work",
            "2",
        ],
        vec![
            "tablebase",
            "build-store",
            "new.r818db",
            "--batch-states",
            "0",
        ],
        vec!["tablebase", "build-store", "new.r818db", "--cache-mb", "0"],
        vec![
            "analyze",
            "--graph-store",
            "graphs.r818db",
            "--reduced-table",
            "missing",
        ],
    ] {
        assert!(
            !run(&args, &directory).status.success(),
            "accepted {args:?}"
        );
    }
    assert!(!directory.0.join("new.r818db").exists());
}

#[test]
fn immutable_graph_pack_export_verify_probe_and_analysis_are_end_to_end() {
    let directory = Temp::new();
    good(run(
        &[
            "tablebase",
            "build-store",
            "small.r818db",
            "--size",
            "2",
            "--cache-mb",
            "1",
        ],
        &directory,
    ));
    let exported = good(run(
        &[
            "tablebase",
            "pack-store",
            "small.r818db",
            "--output",
            "small.r818gp",
            "--block-entries",
            "17",
            "--cache-mb",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(exported.contains("\"saved\":true"));
    assert!(exported.contains("\"states\":\"94\""));
    let verified = good(run(
        &[
            "tablebase",
            "verify-pack",
            "small.r818gp",
            "--cache-mb",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(verified.contains("\"bellman_verified\":true"));
    assert!(verified.contains("\"root_future_margin\":2"));
    let status = good(run(
        &[
            "tablebase",
            "status-pack",
            "small.r818gp",
            "--cache-mb",
            "1",
            "--json",
        ],
        &directory,
    ));
    assert!(status.contains("\"states\":\"94\""));
    let probe = good(run(
        &["tablebase", "probe-pack", "small.r818gp", "--json"],
        &directory,
    ));
    assert!(probe.contains("\"covered\":true"));
    assert!(probe.contains("\"future_margin\":2"));
    let result = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--graph-pack",
            "small.r818gp",
            "--tb-cache-mb",
            "1",
            "--nodes",
            "1",
            "--depth",
            "0",
            "--json",
        ],
        &directory,
    ));
    for value in [
        "\"exact\":true",
        "\"future_margin\":2",
        "\"reduced_hits\":1",
        "\"nodes\":1",
    ] {
        assert!(result.contains(value), "{result}");
    }
    let original = std::fs::read(directory.0.join("small.r818gp")).unwrap();
    let failed = run(
        &[
            "tablebase",
            "pack-store",
            "small.r818db",
            "--output",
            "small.r818gp",
            "--max-work",
            "1",
            "--json",
        ],
        &directory,
    );
    assert!(!failed.status.success());
    assert_eq!(
        std::fs::read(directory.0.join("small.r818gp")).unwrap(),
        original
    );
    for args in [
        vec![
            "tablebase",
            "pack-store",
            "small.r818db",
            "--output",
            "small.r818gp",
            "--block-entries",
            "0",
        ],
        vec![
            "tablebase",
            "verify-pack",
            "small.r818gp",
            "--max-work",
            "1",
        ],
        vec![
            "tablebase",
            "verify-pack",
            "small.r818gp",
            "--max-transitions",
            "0",
        ],
        vec![
            "tablebase",
            "status-pack",
            "small.r818gp",
            "--block-entries",
            "5",
        ],
        vec![
            "analyze",
            "--graph-pack",
            "small.r818gp",
            "--graph-store",
            "small.r818db",
        ],
        vec![
            "analyze",
            "--graph-pack",
            "small.r818gp",
            "--reduced-table",
            "missing",
        ],
    ] {
        assert!(
            !run(&args, &directory).status.success(),
            "accepted {args:?}"
        );
    }
    let lower = good(run(
        &[
            "tablebase",
            "pack-store",
            "small.r818db",
            "--output",
            "lower.r818gp",
            "--max-remaining",
            "0",
            "--max-work",
            "1",
            "--max-transitions",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(lower.contains("\"states\":\"1\""));
    assert!(lower.contains("\"source_root_covered\":false"));
    let lower_status = good(run(
        &["tablebase", "status-pack", "lower.r818gp", "--json"],
        &directory,
    ));
    assert!(lower_status.contains("\"root_future_margin\":null"));
    let lower_verify = good(run(
        &[
            "tablebase",
            "verify-pack",
            "lower.r818gp",
            "--max-work",
            "1",
            "--max-transitions",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(lower_verify.contains("\"bellman_verified\":true"));
    let unfinished = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--graph-pack",
            "lower.r818gp",
            "--nodes",
            "1",
            "--depth",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(unfinished.contains("\"exact\":false"));
    assert!(unfinished.contains("\"reduced_hits\":0"));
    let mut broken = original;
    broken[176] = 0;
    std::fs::write(directory.0.join("small.r818gp"), broken).unwrap();
    let rejected = run(
        &[
            "analyze",
            "--size",
            "2",
            "--graph-pack",
            "small.r818gp",
            "--json",
        ],
        &directory,
    );
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
}

#[test]
fn pure_planning_and_bounded_calibration_never_start_a_large_job() {
    let directory = Temp::new();
    let plan = good(run(
        &[
            "tablebase",
            "plan",
            "--size",
            "5",
            "--max-remaining",
            "60",
            "--workers",
            "64",
            "--edge-rate",
            "1000000",
            "--json",
        ],
        &directory,
    ));
    assert!(plan.contains("\"states\":\"1152921504606846976\""));
    assert!(plan.contains("\"transitions\":\"34587645138205409280\""));
    assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0);
    assert!(
        !run(
            &["tablebase", "bench", "--size", "5", "--max-remaining", "60"],
            &directory
        )
        .status
        .success()
    );
    assert!(
        !run(
            &["tablebase", "plan", "--edge-rate", "1e-320", "--json"],
            &directory
        )
        .status
        .success()
    );
    assert!(
        !run(&["tablebase", "plan", "unexpected-directory"], &directory)
            .status
            .success()
    );
    assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0);
}

#[test]
fn small_database_build_verify_resume_probe_and_search_are_end_to_end() {
    let directory = Temp::new();
    let built = good(run(
        &[
            "tablebase",
            "build",
            "db",
            "--size",
            "2",
            "--max-remaining",
            "12",
            "--chunk-entries",
            "128",
            "--max-states",
            "5000",
            "--max-chunks",
            "100",
            "--json",
        ],
        &directory,
    ));
    assert!(built.contains("\"assigned_work_complete\":true"));
    assert!(built.contains("\"committed_states\":4096"));
    // The existing manifest supplies size and chunk configuration on resume.
    let resumed = good(run(
        &[
            "tablebase",
            "build",
            "db",
            "--max-remaining",
            "12",
            "--json",
        ],
        &directory,
    ));
    assert!(resumed.contains("\"committed_states\":0"));
    let verified = good(run(
        &[
            "tablebase",
            "verify",
            "db",
            "--max-remaining",
            "12",
            "--values",
            "--max-states",
            "5000",
            "--max-chunks",
            "100",
            "--json",
        ],
        &directory,
    ));
    assert!(verified.contains("\"bellman_verified\":true"));
    let bounded = run(
        &[
            "tablebase",
            "verify",
            "db",
            "--max-remaining",
            "12",
            "--values",
            "--max-states",
            "1",
            "--json",
        ],
        &directory,
    );
    assert!(!bounded.status.success());
    assert!(
        String::from_utf8(bounded.stdout)
            .unwrap()
            .contains("\"truncated\":true")
    );
    let probe = good(run(
        &["tablebase", "probe", "db", "--drawn", "0", "--json"],
        &directory,
    ));
    assert!(probe.contains("\"future_margin\":2"));
    let analysis = good(run(
        &[
            "analyze",
            "--size",
            "2",
            "--tablebase",
            "db",
            "--nodes",
            "1",
            "--depth",
            "0",
            "--json",
        ],
        &directory,
    ));
    assert!(analysis.contains("\"exact\":true"));
    assert!(analysis.contains("\"tablebase_hits\":1"));
    let path = directory.0.join("db/layer-12/chunk-000000000000000000.tb");
    let mut data = std::fs::read(&path).unwrap();
    data[64] ^= 1;
    std::fs::write(path, data).unwrap();
    let broken = run(
        &["analyze", "--size", "2", "--tablebase", "db", "--json"],
        &directory,
    );
    assert!(!broken.status.success());
    assert!(
        String::from_utf8(broken.stderr)
            .unwrap()
            .contains("checksum mismatch")
    );
}
