use shark_engine::{
    BoardSize, Player, Position, checksum,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{
    OpenLimits, Phase, PositionStore, Stop, WorkLimits,
    pack::sharded::{ShardExportOptions, ShardOpenLimits},
    positions::jobs::{
        BundleExportOptions, BundleSolveOptions, JobExportOptions, JobSolveOptions, PrepareOptions,
        RetireOptions, bundle_info, solve_bundle, solve_job,
    },
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "r818-jobs-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("source.r818db")
    }
    fn cat(&self) -> PathBuf {
        self.0.join("lower.r818gs")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn work() -> WorkLimits {
    WorkLimits {
        time: None,
        work: 10000,
        states: 10000,
        transitions: 500000,
        ..Default::default()
    }
}
fn open() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..Default::default()
    }
}
fn worker() -> JobSolveOptions {
    JobSolveOptions {
        work: work(),
        reader: ShardOpenLimits {
            cache_bytes: 1 << 20,
            open_parts: 1,
            ..Default::default()
        },
        ..Default::default()
    }
}
fn options(bits: u8) -> JobExportOptions {
    JobExportOptions {
        work: work(),
        partition_bits: bits,
        task_states: 3,
        artifact_bytes: 1 << 20,
        ..Default::default()
    }
}
fn source(t: &Temp, policy: Normalization, hash: u8) -> PositionStore {
    let s = PositionStore::create_with_hash_bits(
        t.db(),
        BoardSize::new(2).unwrap(),
        0,
        policy,
        open(),
        hash,
    )
    .unwrap();
    let r = s.census(work()).unwrap();
    assert_eq!(r.stopped, Stop::PhaseBoundary);
    assert_eq!(r.status.phase, Phase::Solve);
    assert_eq!(r.status.solved, 0);
    let again = s.census(work()).unwrap();
    assert_eq!(again.work, 0);
    assert_eq!(again.commits, 0);
    s
}
fn jobs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(dir.join("jobs.txt"))
        .unwrap()
        .lines()
        .map(|s| dir.join(s))
        .collect()
}
fn states(job: &Path) -> u64 {
    u64::from_le_bytes(std::fs::read(job).unwrap()[192..200].try_into().unwrap())
}
fn lower(s: &PositionStore, t: &Temp, layer: u8) -> Option<PathBuf> {
    if layer == 0 {
        return None;
    }
    let mut o = ShardExportOptions::default();
    o.pack.work = work();
    o.pack.max_remaining = Some(layer - 1);
    o.partition_bits = 2.min(s.hash_bits());
    o.artifact_bytes = 1 << 20;
    s.export_shards(t.cat(), o).unwrap();
    Some(t.cat())
}
fn seed(header: &[u8], result: bool) -> u64 {
    let mut crc = checksum::update(0, &header[16..168]);
    crc = checksum::update(crc, &header[168..184]);
    crc = checksum::update(crc, &header[184..186]);
    let prefix = u16::from_le_bytes(header[186..188].try_into().unwrap());
    crc = checksum::update(crc, &u64::from(prefix).to_le_bytes());
    crc = checksum::update(crc, &header[200..208]);
    if result {
        crc = checksum::update(crc, &header[216..224]);
    }
    crc
}
fn recheck(bytes: &mut [u8], payload: bool) {
    if payload {
        let crc = checksum::update(seed(bytes, true), &bytes[256..]);
        bytes[208..216].copy_from_slice(&crc.to_le_bytes());
    }
    bytes[224..232].fill(0);
    let crc = checksum::update(0, &bytes[..256]);
    bytes[224..232].copy_from_slice(&crc.to_le_bytes());
}
fn score(p: Position, m: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = m.get(&key) {
        return v;
    }
    let mut best = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for edge in p.legal_moves() {
        let mut c = p;
        c.play(edge).unwrap();
        let value = score(c, m);
        best = if p.player() == Player::Zero {
            best.max(value)
        } else {
            best.min(value)
        };
    }
    m.insert(key, best);
    best
}
fn check_all(s: &PositionStore) {
    let size = BoardSize::new(2).unwrap();
    let mut memo = HashMap::new();
    for drawn in 0..=size.edge_mask() {
        let mut p = Position::new(size);
        for edge in p.legal_moves().collect::<Vec<_>>() {
            if drawn & (1 << edge.index(size).unwrap()) != 0 {
                p.play(edge).unwrap();
            }
        }
        let expected = score(p, &mut memo);
        let probe = s.probe(Graph::from_position(p)).unwrap().unwrap();
        assert_eq!(
            p.margin()
                + if p.player() == Player::Zero {
                    probe.value
                } else {
                    -probe.value
                },
            expected
        );
        if let Some(action) = probe.best {
            let mut child = p;
            child.play(physical_action(p, action).unwrap()).unwrap();
            assert_eq!(score(child, &mut memo), expected);
        }
    }
}
fn pipeline(t: &Temp, policy: Normalization, hash: u8, bits: u8, bad_root: bool) -> PositionStore {
    pipeline_retiring(t, policy, hash, bits, bad_root, false)
}
fn pipeline_retiring(
    t: &Temp,
    policy: Normalization,
    hash: u8,
    bits: u8,
    bad_root: bool,
    retire: bool,
) -> PositionStore {
    let mut s = source(t, policy, hash);
    let count = s.status().unwrap().states;
    let mut step = 0;
    let mut resumed = false;
    let mut last_layer = None;
    let mut worker_cuts = 0;
    let census_cuts = s.status().unwrap().transitions;
    while s.status().unwrap().phase == Phase::Solve {
        let package = t.0.join(format!("layer-{step}"));
        let r = s.export_jobs(&package, options(bits)).unwrap();
        assert!(last_layer.is_none_or(|layer| r.layer > layer));
        last_layer = Some(r.layer);
        let input = lower(&s, t, r.layer);
        let jobs = jobs(&package);
        assert_eq!(r.jobs, jobs.len() as u64);
        assert_eq!(r.states, jobs.iter().map(|p| states(p)).sum::<u64>());
        assert!(r.max_job_states <= 3);
        let results = (0..jobs.len())
            .map(|i| t.0.join(format!("result-{step}-{i}")))
            .collect::<Vec<_>>();
        // Completion order is independent of ingestion order.
        for i in (0..jobs.len()).rev() {
            let report = solve_job(&jobs[i], input.as_deref(), &results[i], worker()).unwrap();
            assert_eq!(report.file_bytes, 256 + states(&jobs[i]));
            worker_cuts += u128::from(report.transitions);
        }
        if jobs.len() > 1 {
            let before = s.status().unwrap();
            assert!(
                s.ingest_job(jobs.last().unwrap(), results.last().unwrap(), work())
                    .is_err()
            );
            assert_eq!(s.status().unwrap().solved, before.solved);
        }
        for (job, result) in jobs.iter().zip(results.iter()) {
            if bad_root && r.layer == 12 {
                let mut bytes = std::fs::read(result).unwrap();
                assert_eq!(bytes.len(), 257);
                assert_eq!(bytes[256], 2);
                bytes[256] = 0;
                recheck(&mut bytes, true);
                std::fs::write(result, bytes).unwrap();
            }
            if !resumed && states(job) > 1 {
                let mut small = work();
                small.work = 1;
                small.batch_states = 1;
                let partial = s.ingest_job(job, result, small).unwrap();
                assert_eq!(partial.position, 1);
                assert!(!partial.complete());
                assert_eq!(partial.stopped, Stop::WorkBudget);
                if retire {
                    assert!(s.retire_job(job, result, RetireOptions::default()).is_err());
                    assert!(job.exists() && result.exists());
                }
                drop(s);
                s = PositionStore::open(t.db(), open()).unwrap();
                let rest = s.ingest_job(job, result, work()).unwrap();
                assert_eq!(rest.prior_applied, 1);
                assert!(rest.complete());
                resumed = true;
            } else {
                assert!(s.ingest_job(job, result, work()).unwrap().complete());
            }
            let before = s.status().unwrap();
            let replay = s.ingest_job(job, result, work()).unwrap();
            assert!(replay.complete());
            assert_eq!(replay.applied, 0);
            assert_eq!(replay.commits, 0);
            assert_eq!(s.status().unwrap().solved, before.solved);
            assert_eq!(s.status().unwrap().transitions, before.transitions);
            assert!(s.probe(s.root_graph()).is_err());
            if retire {
                assert!(
                    s.retire_job(job, result, RetireOptions::default())
                        .unwrap()
                        .complete
                );
                assert!(!job.exists() && !result.exists());
            }
        }
        step += 1;
        assert!(step <= 13);
    }
    assert!(resumed);
    let before = s.status().unwrap();
    assert_eq!(before.phase, Phase::Verify);
    assert_eq!(before.solved, count);
    assert_eq!(before.transitions, census_cuts + worker_cuts);
    assert_eq!(s.census(work()).unwrap().stopped, Stop::PhaseBoundary);
    if bad_root {
        assert!(s.run(work()).is_err());
        assert_ne!(s.status().unwrap().phase, Phase::Complete);
    } else {
        let r = s.run(work()).unwrap();
        assert_eq!(r.stopped, Stop::Complete);
        assert_eq!(r.status.transitions, census_cuts + 2 * worker_cuts);
        check_all(&s);
    }
    s
}

#[test]
fn complete_worker_pipeline_matches_all_small_values_and_actions_and_resumes_receipts() {
    for (policy, hash, bits) in [
        (Normalization::None, 64, 2),
        (Normalization::CapturePrefixes, 0, 0),
    ] {
        let t = Temp::new();
        let s = pipeline(&t, policy, hash, bits, false);
        assert_eq!(s.status().unwrap().root_future_margin, Some(2));
    }
}
#[test]
fn a_false_score_with_valid_checksums_never_completes_independent_verification() {
    let t = Temp::new();
    let mut s = pipeline_retiring(&t, Normalization::CapturePrefixes, 64, 2, true, true);
    assert!(s.probe(s.root_graph()).is_err());
    assert!(
        s.export_shards(t.cat(), ShardExportOptions::default())
            .is_err()
    );
    let verified = s.status().unwrap().verified;
    assert!(verified > 0);
    let recovered = s.restart_solving(true).unwrap();
    assert_eq!(recovered.reused_verified_prefix, verified);
    let final_pass = s.run(work()).unwrap();
    assert_eq!(final_pass.work, 2 * (94 - verified));
    assert_eq!(final_pass.status.root_future_margin, Some(2));
    assert_eq!(final_pass.status.expanded, 94);
    assert_eq!(final_pass.status.solve_epoch, 1);
    check_all(&s);
}
#[test]
fn package_and_worker_budgets_preserve_source_and_previous_outputs() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let checkpoint = s.status().unwrap();
    let entries = std::fs::read_dir(&t.0).unwrap().count();
    for variant in 0..10 {
        let mut o = options(2);
        match variant {
            0 => o.work.work = 0,
            1 => o.work.states = 0,
            2 => o.work.time = Some(Duration::ZERO),
            3 => o.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            4 => o.artifact_bytes = 255,
            5 => o.task_states = 0,
            6 => o.max_tasks = 0,
            7 => o.partition_bits = 17,
            8 => o.artifact_bytes = 257,
            9 => o.artifact_bytes = 0,
            _ => unreachable!(),
        }
        assert!(s.export_jobs(t.0.join("rejected"), o).is_err());
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), entries);
        assert_eq!(s.status().unwrap().solved, checkpoint.solved);
    }
    let package = t.0.join("jobs");
    s.export_jobs(&package, options(2)).unwrap();
    let job = jobs(&package).remove(0);
    let output = t.0.join("result");
    solve_job(&job, None, &output, worker()).unwrap();
    let prior = std::fs::read(&output).unwrap();
    for variant in 0..6 {
        let mut o = worker();
        match variant {
            0 => o.work.work = 0,
            1 => o.work.states = 0,
            2 => o.work.time = Some(Duration::ZERO),
            3 => o.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            4 => o.artifact_bytes = 256,
            5 => o.reader.canonical_branches = 0,
            _ => unreachable!(),
        }
        assert!(solve_job(&job, None, &output, o).is_err());
        assert_eq!(std::fs::read(&output).unwrap(), prior);
    }
    assert!(solve_job(&job, None, &job, worker()).is_err());
    assert!(s.export_jobs(&package, options(2)).is_err());
    let mut zero = work();
    zero.work = 0;
    let r = s.ingest_job(&job, &output, zero).unwrap();
    assert!(!r.complete());
    assert_eq!(r.applied, 0);
    assert!(
        s.ingest_job(
            &job,
            &output,
            WorkLimits {
                batch_states: 0,
                ..work()
            }
        )
        .is_err()
    );
}
#[test]
fn malformed_headers_context_and_result_payloads_are_rejected_before_ingestion() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("jobs");
    s.export_jobs(&package, options(2)).unwrap();
    let job = jobs(&package).remove(0);
    let result = t.0.join("result");
    solve_job(&job, None, &result, worker()).unwrap();
    let pristine = std::fs::read(&result).unwrap();
    let checkpoint = s.status().unwrap();
    for offset in [
        0, 8, 12, 16, 24, 25, 26, 168, 184, 185, 186, 188, 192, 200, 208, 216, 224, 232, 240, 248,
        256,
    ] {
        let mut bytes = pristine.clone();
        bytes[offset] ^= 0x80;
        if offset != 224 {
            recheck(&mut bytes, false);
        }
        std::fs::write(&result, bytes).unwrap();
        assert!(
            s.ingest_job(&job, &result, work()).is_err(),
            "accepted offset {offset}"
        );
        assert_eq!(s.status().unwrap().solved, checkpoint.solved);
    }
    for len in [0, 8, 255, 256, 258] {
        let mut bytes = pristine.clone();
        bytes.resize(len, 0);
        std::fs::write(&result, bytes).unwrap();
        assert!(s.ingest_job(&job, &result, work()).is_err());
    }
    std::fs::write(&result, &pristine).unwrap();
    s.ingest_job(&job, &result, work()).unwrap();
    let mut conflict = pristine.clone();
    conflict[240] = 1;
    recheck(&mut conflict, false);
    std::fs::write(&result, conflict).unwrap();
    assert!(s.ingest_job(&job, &result, work()).is_err());
    assert_eq!(s.status().unwrap().solved, 1);
}

#[test]
fn workers_reject_missing_wrong_or_nonlower_inputs_and_bad_physical_ranks() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("terminal");
    s.export_jobs(&package, options(2)).unwrap();
    let terminal = jobs(&package).remove(0);
    let result = t.0.join("terminal-result");
    solve_job(&terminal, None, &result, worker()).unwrap();
    s.ingest_job(&terminal, &result, work()).unwrap();
    let package = t.0.join("next");
    let r = s.export_jobs(&package, options(2)).unwrap();
    assert!(r.layer > 0);
    let job = jobs(&package).remove(0);
    let inputs = lower(&s, &t, r.layer).unwrap();
    let result = t.0.join("next-result");
    solve_job(&job, Some(&inputs), &result, worker()).unwrap();
    let saved = std::fs::read(&result).unwrap();
    assert!(solve_job(&job, None, &result, worker()).is_err());
    let mut zero = worker();
    zero.work.transitions = 0;
    assert!(solve_job(&job, Some(&inputs), &result, zero).is_err());
    assert_eq!(std::fs::read(&result).unwrap(), saved);
    let wrong = Temp::new();
    let full = PositionStore::create(
        wrong.db(),
        BoardSize::new(1).unwrap(),
        0,
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    full.run(work()).unwrap();
    let mut o = ShardExportOptions::default();
    o.pack.work = work();
    o.artifact_bytes = 1 << 20;
    full.export_shards(wrong.cat(), o.clone()).unwrap();
    assert!(solve_job(&job, Some(&wrong.cat()), &result, worker()).is_err());
    let same = Temp::new();
    let full = PositionStore::create(
        same.db(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    full.run(work()).unwrap();
    full.export_shards(same.cat(), o).unwrap();
    assert!(solve_job(&job, Some(&same.cat()), &result, worker()).is_err());
    let mut snapshot = worker();
    snapshot.reuse_snapshot = true;
    assert!(solve_job(&job, Some(&wrong.cat()), &result, snapshot.clone()).is_err());
    solve_job(&job, Some(&same.cat()), &result, snapshot).unwrap();
    assert_eq!(std::fs::read(&result).unwrap(), saved);
    assert!(solve_job(&job, Some(&inputs), &inputs, worker()).is_err());
    let mut bad = std::fs::read(&job).unwrap();
    assert!(bad.len() > 256);
    bad[256] = 255;
    let crc = checksum::update(seed(&bad, false), &bad[256..]);
    bad[208..216].copy_from_slice(&crc.to_le_bytes());
    recheck(&mut bad, false);
    std::fs::write(&job, bad).unwrap();
    assert!(solve_job(&job, Some(&inputs), &result, worker()).is_err());
    assert_eq!(std::fs::read(&result).unwrap(), saved);
}

#[test]
fn tiny_five_board_job_keeps_forced_capture_offset_and_zero_width_rank() {
    let t = Temp::new();
    let size = BoardSize::FIVE;
    let mut remaining = 0;
    for row in 0..5 {
        for col in [1, 3, 5] {
            remaining |= 1
                << shark_engine::Move::new(2 * row + 1, 2 * col)
                    .unwrap()
                    .index(size)
                    .unwrap();
        }
    }
    let drawn = size.edge_mask() ^ remaining;
    let s =
        PositionStore::create(t.db(), size, drawn, Normalization::CapturePrefixes, open()).unwrap();
    assert_eq!(s.census(work()).unwrap().status.states, 1);
    let package = t.0.join("jobs");
    let r = s.export_jobs(&package, options(0)).unwrap();
    assert_eq!(r.layer, 0);
    assert_eq!(r.states, 1);
    let job = jobs(&package).remove(0);
    assert_eq!(std::fs::metadata(&job).unwrap().len(), 256);
    let result = t.0.join("result");
    let r = solve_job(&job, None, &result, worker()).unwrap();
    assert_eq!(r.transitions, 0);
    assert!(s.ingest_job(&job, &result, work()).unwrap().complete());
    assert_eq!(s.status().unwrap().phase, Phase::Verify);
    s.run(work()).unwrap();
    let value = s.probe(s.root_graph()).unwrap().unwrap();
    assert_eq!(value.value, 25);
    assert_eq!(value.prefix_captures, 25);
    drop(s);
    let s = PositionStore::open(t.db(), open()).unwrap();
    assert_eq!(s.ingest_job(&job, &result, work()).unwrap().applied, 0);
}

fn packed_options() -> BundleExportOptions {
    BundleExportOptions {
        jobs: JobExportOptions {
            partition_bits: 0,
            task_states: 5,
            work: work(),
            ..Default::default()
        },
        volume_bytes: 4096,
        index_scratch_bytes: 64,
    }
}
fn packed_worker() -> BundleSolveOptions {
    BundleSolveOptions {
        work: work(),
        reader: worker().reader,
        result_data_bytes: 1 << 20,
        ..Default::default()
    }
}
fn volumes(path: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(path.join("volumes.txt"))
        .unwrap()
        .lines()
        .map(|s| path.join(s))
        .collect()
}
fn packed_pipeline(t: &Temp, s: PositionStore, epoch: u64, bad_root: bool) -> PositionStore {
    packed_pipeline_retiring(t, s, epoch, bad_root, false)
}
fn packed_pipeline_retiring(
    t: &Temp,
    mut s: PositionStore,
    epoch: u64,
    bad_root: bool,
    retire: bool,
) -> PositionStore {
    let mut layer = 0;
    let mut partial = false;
    while s.status().unwrap().phase == Phase::Solve {
        let package = t.0.join(format!("packed-{epoch}-{layer}"));
        let r = s.export_job_bundles(&package, packed_options()).unwrap();
        assert_eq!(r.jobs.solve_epoch, epoch);
        assert_eq!(r.volumes, volumes(&package).len() as u64);
        assert!(r.max_volume_bytes <= 4096 && r.peak_index_scratch_bytes <= 64);
        assert!(!package.join("jobs.txt").exists());
        assert!(!package.join("index.pending").exists());
        let input = lower(&s, t, r.jobs.layer);
        let mut jobs = 0;
        let mut rows = 0;
        for (v, path) in volumes(&package).iter().enumerate() {
            let info = bundle_info(path, 256).unwrap();
            assert_eq!(info.first_job, jobs);
            jobs += info.jobs;
            rows += info.states;
            let output = t.0.join(format!("results-{epoch}-{layer}-{v}.r818db"));
            let mut tiny = packed_worker();
            tiny.work.work = 1;
            tiny.work.batch_states = 1;
            let first = solve_bundle(path, input.as_deref(), &output, tiny).unwrap();
            assert_eq!(first.prior_states, 0);
            assert_eq!(first.computed, 1);
            if info.states > 1 {
                assert!(!first.complete);
                assert_eq!(first.stopped, Stop::WorkBudget);
                partial = true;
            }
            let rest = solve_bundle(path, input.as_deref(), &output, packed_worker()).unwrap();
            assert!(rest.complete);
            assert_eq!(rest.prior_states, 1);
            assert_eq!(rest.computed, info.states - 1);
            assert_eq!(
                solve_bundle(path, input.as_deref(), &output, packed_worker())
                    .unwrap()
                    .computed,
                0
            );
            if bad_root && r.jobs.layer == 12 {
                false_packed_root(&output);
            }
            let mut tiny = work();
            tiny.work = 1;
            tiny.batch_states = 1;
            let first = s.ingest_bundle(path, &output, tiny).unwrap();
            assert_eq!(first.applied, 1);
            if retire && !first.complete {
                assert!(
                    s.retire_bundle(path, &output, RetireOptions::default())
                        .is_err()
                );
                assert!(path.exists() && output.exists());
            }
            drop(s);
            s = PositionStore::open(t.db(), open()).unwrap();
            let rest = s.ingest_bundle(path, &output, work()).unwrap();
            assert!(rest.complete);
            assert_eq!(rest.applied, info.states - 1);
            let replay = s.ingest_bundle(path, &output, work()).unwrap();
            assert!(replay.complete);
            assert_eq!(replay.applied, 0);
            assert_eq!(replay.work, 0);
            assert!(s.probe(s.root_graph()).is_err());
            if retire {
                assert!(
                    s.retire_bundle(path, &output, RetireOptions::default())
                        .unwrap()
                        .complete
                );
                assert!(!path.exists() && !output.exists());
            }
        }
        assert_eq!(jobs, r.jobs.jobs);
        assert_eq!(rows, r.jobs.states);
        layer += 1;
        assert!(layer <= 13);
    }
    assert!(partial);
    if bad_root {
        assert!(s.run(work()).is_err());
    } else {
        assert_eq!(s.run(work()).unwrap().status.root_future_margin, Some(2));
        check_all(&s);
    }
    s
}
fn false_packed_root(path: &Path) {
    use redb::ReadableTable;
    let db = redb::Database::open(path).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut scores = tx
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                "r818_worker_scores_v1",
            ))
            .unwrap();
        let key = {
            let (k, v) = scores.iter().unwrap().next().unwrap().unwrap();
            assert_eq!(v.value(), &[2]);
            k.value().to_vec()
        };
        scores.insert(key.as_slice(), [0].as_slice()).unwrap();
        let mut tasks = tx
            .open_table(redb::TableDefinition::<u64, &[u8]>::new(
                "r818_worker_tasks_v1",
            ))
            .unwrap();
        let (k, mut state) = {
            let (k, v) = tasks.iter().unwrap().next().unwrap().unwrap();
            (k.value(), v.value().to_vec())
        };
        let mut header = state[..256].to_vec();
        let crc = header[224..232].to_vec();
        header[216..224].copy_from_slice(&crc);
        let crc = checksum::update(seed(&header, true), &[0]);
        state[280..288].copy_from_slice(&crc.to_le_bytes());
        tasks.insert(k, state.as_slice()).unwrap();
    }
    tx.commit().unwrap();
}
#[test]
fn packed_workers_resume_inside_tasks_and_ingestion_reopens_and_replays_across_epochs() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 0);
    let mut s = packed_pipeline(&t, s, 0, false);
    let old = volumes(&t.0.join("packed-0-0")).remove(0);
    let result = t.0.join("results-0-0-0.r818db");
    let count = s.status().unwrap().expanded;
    s.restart_solving(false).unwrap();
    assert!(s.ingest_bundle(old, &result, work()).is_err());
    let s = packed_pipeline(&t, s, 1, false);
    assert_eq!(s.status().unwrap().expanded, count);
    let reference = Temp::new();
    let plain = source(&reference, Normalization::None, 64);
    assert_eq!(
        packed_pipeline(&reference, plain, 0, false)
            .status()
            .unwrap()
            .states,
        192
    );
}
#[test]
fn packed_false_scores_with_repaired_crcs_fail_independent_verification_and_can_be_recovered() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let mut s = packed_pipeline_retiring(&t, s, 0, true, true);
    assert!(s.probe(s.root_graph()).is_err());
    let prefix = s.status().unwrap().verified;
    assert!(prefix > 0);
    s.restart_solving(true).unwrap();
    let r = s.run(work()).unwrap();
    assert_eq!(r.work, 2 * (94 - prefix));
    check_all(&s);
}
#[test]
fn packed_budgets_and_corrupt_indexes_preserve_source_and_result_checkpoints() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let before = s.status().unwrap();
    for variant in 0..7 {
        let mut o = packed_options();
        match variant {
            0 => o.volume_bytes = 543,
            1 => o.index_scratch_bytes = 31,
            2 => o.jobs.max_tasks = 0,
            3 => o.jobs.work.work = 0,
            4 => o.jobs.artifact_bytes = 1,
            5 => o.jobs.work.time = Some(Duration::ZERO),
            6 => o.jobs.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            _ => unreachable!(),
        }
        assert!(s.export_job_bundles(t.0.join("rejected"), o).is_err());
        assert!(!t.0.join("rejected").exists());
        assert_eq!(s.status().unwrap().solved, before.solved);
    }
    let package = t.0.join("packed");
    s.export_job_bundles(&package, packed_options()).unwrap();
    let path = volumes(&package).remove(0);
    let pristine = std::fs::read(&path).unwrap();
    let output = t.0.join("results.r818db");
    for offset in [
        0,
        8,
        16,
        184,
        192,
        200,
        208,
        216,
        224,
        232,
        240,
        248,
        256,
        272,
        pristine.len() - 1,
    ] {
        let mut b = pristine.clone();
        b[offset] ^= 0x80;
        std::fs::write(&path, b).unwrap();
        assert!(solve_bundle(&path, None, &output, packed_worker()).is_err());
    }
    std::fs::write(&path, pristine).unwrap();
    let r = solve_bundle(&path, None, &output, packed_worker()).unwrap();
    assert!(r.complete);
    let mut small = packed_worker();
    small.result_data_bytes = 1;
    assert!(solve_bundle(&path, None, &output, small).is_err());
    assert_eq!(
        solve_bundle(&path, None, &output, packed_worker())
            .unwrap()
            .prior_states,
        1
    );
    assert!(solve_bundle(&path, None, &path, packed_worker()).is_err());
    assert_eq!(s.status().unwrap().solved, 0);
    s.run(WorkLimits {
        work: 1,
        batch_states: 1,
        ..work()
    })
    .unwrap();
    let next = t.0.join("next-packed");
    let report = s.export_job_bundles(&next, packed_options()).unwrap();
    let input = lower(&s, &t, report.jobs.layer).unwrap();
    let generation = std::fs::read_dir(&t.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".r818-shards-")
        })
        .unwrap();
    let protected = generation.join("new-result.r818db");
    assert!(
        solve_bundle(
            volumes(&next).remove(0),
            Some(&input),
            &protected,
            packed_worker()
        )
        .is_err()
    );
    assert!(!protected.exists());
    let next = t.0.join("next-files");
    s.export_jobs(&next, options(2)).unwrap();
    assert!(solve_job(jobs(&next).remove(0), Some(&input), &protected, worker()).is_err());
    assert!(!protected.exists());
}

#[test]
fn packed_result_checkpoints_survive_process_exit_and_discard_uncommitted_scores() {
    const VARIABLE: &str = "R818_PACKED_RESULT_CRASH";
    if let Some(path) = std::env::var_os(VARIABLE) {
        let db = redb::Database::open(path).unwrap();
        let tx = db.begin_write().unwrap();
        let mut meta = tx
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_worker_meta_v1",
            ))
            .unwrap();
        meta.insert(1, b"uncommitted progress".as_slice()).unwrap();
        let mut scores = tx
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                "r818_worker_scores_v1",
            ))
            .unwrap();
        scores
            .insert([0; 16].as_slice(), [127; 4096].as_slice())
            .unwrap();
        std::process::exit(0);
    }
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.run(WorkLimits {
        work: 1,
        batch_states: 1,
        ..work()
    })
    .unwrap();
    let package = t.0.join("packed");
    s.export_job_bundles(&package, packed_options()).unwrap();
    let path = volumes(&package).remove(0);
    let info = bundle_info(&path, 256).unwrap();
    assert_eq!(info.states, 2);
    let input = lower(&s, &t, info.layer);
    let output = t.0.join("results.r818db");
    let mut small = packed_worker();
    small.work.work = 1;
    small.work.batch_states = 1;
    assert_eq!(
        solve_bundle(&path, input.as_deref(), &output, small)
            .unwrap()
            .committed_states,
        1
    );
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "packed_result_checkpoints_survive_process_exit_and_discard_uncommitted_scores",
            "--nocapture",
        ])
        .env(VARIABLE, &output)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let r = solve_bundle(&path, input.as_deref(), &output, packed_worker()).unwrap();
    assert!(r.complete);
    assert_eq!(r.prior_states, 1);
    assert_eq!(r.computed, 1);
    assert_eq!(s.ingest_bundle(path, output, work()).unwrap().applied, 2);
    assert_eq!(s.run(work()).unwrap().status.root_future_margin, Some(2));
}

fn streaming_options() -> PrepareOptions {
    let mut export = packed_options();
    export.volume_bytes = 550;
    export.jobs.task_states = 1000;
    export.jobs.work.work = 1;
    export.jobs.work.batch_states = 1;
    PrepareOptions {
        export,
        seal_copy_bytes: 7,
    }
}
fn stream_pipeline(t: &Temp, s: PositionStore, epoch: u64) -> PositionStore {
    stream_pipeline_retiring(t, s, epoch, false)
}
fn stream_pipeline_retiring(
    t: &Temp,
    mut s: PositionStore,
    epoch: u64,
    retire: bool,
) -> PositionStore {
    let mut step = 0;
    let mut partial = false;
    let mut prefix_consumed = false;
    while s.status().unwrap().phase == Phase::Solve {
        let package = t.0.join(format!("stream-{epoch}-{step}"));
        let mut applied = 0;
        let mut calls = 0;
        let mut ready = Vec::<(PathBuf, Vec<u8>)>::new();
        loop {
            let r = s.prepare_stream(&package, streaming_options()).unwrap();
            calls += 1;
            assert!(calls < 1000);
            assert_eq!(r.solve_epoch, epoch);
            assert!(r.newly_prepared <= 1);
            if !r.complete {
                partial = true;
                assert!(r.progressed);
            }
            for (path, bytes) in &ready {
                if retire {
                    assert!(!path.exists() && retired_marker(path).exists());
                } else {
                    assert_eq!(&std::fs::read(path).unwrap(), bytes);
                }
            }
            let paths = volumes(&package);
            assert_eq!(paths.len() as u64, r.volumes);
            if applied < r.volumes {
                if !r.complete {
                    prefix_consumed = true;
                }
                let input = lower(&s, t, r.layer);
                for path in paths.iter().skip(applied as usize) {
                    let output =
                        t.0.join(format!("stream-result-{epoch}-{step}-{applied}.r818db"));
                    assert!(
                        solve_bundle(path, input.as_deref(), &output, packed_worker())
                            .unwrap()
                            .complete
                    );
                    assert!(s.ingest_bundle(path, &output, work()).unwrap().complete);
                    let bytes = if retire {
                        assert!(
                            s.retire_bundle(path, &output, RetireOptions::default())
                                .unwrap()
                                .complete
                        );
                        Vec::new()
                    } else {
                        std::fs::read(path).unwrap()
                    };
                    ready.push((path.clone(), bytes));
                    applied += 1;
                }
            }
            drop(s);
            s = PositionStore::open(t.db(), open()).unwrap();
            if r.complete {
                let noop = s.prepare_stream(&package, streaming_options()).unwrap();
                assert!(noop.complete);
                assert!(!noop.progressed);
                assert_eq!(noop.commits, 0);
                assert_eq!(noop.newly_prepared, 0);
                break;
            }
        }
        step += 1;
        assert!(step <= 13);
    }
    assert!(partial && prefix_consumed);
    s.run(work()).unwrap();
    check_all(&s);
    s
}
#[test]
fn streaming_preparation_resumes_ranks_and_seals_while_consumers_advance_the_source() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 0);
    let mut s = stream_pipeline(&t, s, 0);
    assert_eq!(s.status().unwrap().root_future_margin, Some(2));
    let rows = s.status().unwrap().expanded;
    s.restart_solving(false).unwrap();
    assert!(
        s.prepare_stream(t.0.join("stream-0-0"), streaming_options())
            .is_err()
    );
    let s = stream_pipeline_retiring(&t, s, 1, true);
    assert_eq!(s.status().unwrap().expanded, rows);
}
#[test]
fn streaming_preparation_restores_uncommitted_rank_index_and_task_header_writes() {
    const VARIABLE: &str = "R818_PREPARATION_CRASH";
    if let Some(root) = std::env::var_os(VARIABLE) {
        use std::io::{Seek, SeekFrom, Write};
        let root = PathBuf::from(root);
        let mut data = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("data.pending"))
            .unwrap();
        data.seek(SeekFrom::Start(256)).unwrap();
        data.write_all(&[255; 256]).unwrap();
        data.seek(SeekFrom::End(0)).unwrap();
        data.write_all(&[255; 2048]).unwrap();
        data.sync_all().unwrap();
        let mut index = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join("index.pending"))
            .unwrap();
        index.write_all(&[255; 32]).unwrap();
        index.sync_all().unwrap();
        let db = redb::Database::open(root.join("preparation.r818db")).unwrap();
        let tx = db.begin_write().unwrap();
        let mut meta = tx
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_preparation_v1",
            ))
            .unwrap();
        meta.insert(1, b"uncommitted checkpoint".as_slice())
            .unwrap();
        std::process::exit(0);
    }
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.run(WorkLimits {
        work: 1,
        batch_states: 1,
        ..work()
    })
    .unwrap();
    let package = t.0.join("stream");
    let mut o = streaming_options();
    o.export.volume_bytes = 4096;
    o.seal_copy_bytes = 1024;
    let r = s.prepare_stream(&package, o.clone()).unwrap();
    assert_eq!(r.prepared_states, 1);
    assert!(!r.complete);
    assert_eq!(r.volumes, 0);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "streaming_preparation_restores_uncommitted_rank_index_and_task_header_writes",
            "--nocapture",
        ])
        .env(VARIABLE, &package)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let resumed = s.prepare_stream(&package, o).unwrap();
    assert!(resumed.complete);
    assert_eq!(resumed.prior_states, 1);
    assert_eq!(resumed.newly_prepared, 1);
    let info = bundle_info(volumes(&package).remove(0), 256).unwrap();
    let input = lower(&s, &t, info.layer);
    let output = t.0.join("results.r818db");
    assert!(
        solve_bundle(
            volumes(&package).remove(0),
            input.as_deref(),
            &output,
            packed_worker()
        )
        .unwrap()
        .complete
    );
    s.ingest_bundle(volumes(&package).remove(0), output, work())
        .unwrap();
    assert_eq!(s.run(work()).unwrap().status.root_future_margin, Some(2));
}
#[test]
fn streaming_preparation_resumes_limits_and_rejects_layout_or_source_cursor_changes() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("stream");
    let mut o = streaming_options();
    o.export.jobs.work.work = 0;
    let r = s.prepare_stream(&package, o.clone()).unwrap();
    assert_eq!(r.stopped, Stop::WorkBudget);
    assert_eq!(r.prepared_states, 0);
    o.export.jobs.work.work = 10;
    o.export.jobs.artifact_bytes = 2500;
    let r = s.prepare_stream(&package, o.clone()).unwrap();
    assert_eq!(r.stopped, Stop::ArtifactBudget);
    assert_eq!(r.prepared_states, 0);
    o.export.jobs.artifact_bytes = 1 << 20;
    o.export.jobs.work.states = 0;
    assert_eq!(
        s.prepare_stream(&package, o.clone()).unwrap().stopped,
        Stop::StateBudget
    );
    let mut wrong = o.clone();
    wrong.export.volume_bytes += 1;
    assert!(s.prepare_stream(&package, wrong).is_err());
    s.run(WorkLimits {
        work: 1,
        batch_states: 1,
        ..work()
    })
    .unwrap();
    assert!(s.prepare_stream(&package, o.clone()).is_err());
    assert_eq!(s.status().unwrap().solved, 1);
}

#[test]
fn streaming_preparation_adopts_a_synced_rename_without_republishing_or_skipping_rows() {
    use redb::ReadableTable;
    use std::io::{Seek, SeekFrom, Write};
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("stream");
    let mut o = streaming_options();
    o.seal_copy_bytes = 31;
    let first = s.prepare_stream(&package, o.clone()).unwrap();
    assert!(!first.complete);
    assert_eq!(first.copied_index_bytes, 31);
    assert_eq!(first.volumes, 0);
    let db = redb::Database::open(package.join("preparation.r818db")).unwrap();
    let tx = db.begin_write().unwrap();
    let (mut cp, context) = {
        let meta = tx
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_preparation_v1",
            ))
            .unwrap();
        (
            meta.get(1).unwrap().unwrap().value().to_vec(),
            meta.get(0).unwrap().unwrap().value().to_vec(),
        )
    };
    let index = std::fs::read(package.join("index.pending")).unwrap();
    assert_eq!(index.len(), 32);
    let mut data = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(package.join("data.pending"))
        .unwrap();
    data.seek(SeekFrom::End(0)).unwrap();
    data.write_all(&index[31..]).unwrap();
    cp[88..96].copy_from_slice(&32u64.to_le_bytes());
    cp[256..264].copy_from_slice(&544u64.to_le_bytes());
    let crc = checksum::update(checksum::update(0, &context), &cp[..632]);
    cp[632..].copy_from_slice(&crc.to_le_bytes());
    {
        tx.open_table(redb::TableDefinition::<u8, &[u8]>::new(
            "r818_preparation_v1",
        ))
        .unwrap()
        .insert(1, cp.as_slice())
        .unwrap();
    }
    tx.commit().unwrap();
    drop(db);
    let mut header = [0; 256];
    header[..8].copy_from_slice(b"R818WB01");
    header[8..12].copy_from_slice(&1u32.to_le_bytes());
    header[12..16].copy_from_slice(&256u32.to_le_bytes());
    header[16..184].copy_from_slice(&context[16..184]);
    header[184] = context[192];
    header[185] = context[193];
    for (dst, src) in [
        (192, 208),
        (200, 216),
        (208, 224),
        (216, 264),
        (224, 240),
        (232, 232),
    ] {
        header[dst..dst + 8].copy_from_slice(&cp[src..src + 8]);
    }
    header[248..].copy_from_slice(&context[184..192]);
    let crc = checksum::update(0, &header);
    header[240..248].copy_from_slice(&crc.to_le_bytes());
    data.seek(SeekFrom::Start(0)).unwrap();
    data.write_all(&header).unwrap();
    data.sync_all().unwrap();
    drop(data);
    let published = package.join("0000000000000000.r818jobs");
    std::fs::rename(package.join("data.pending"), &published).unwrap();
    std::fs::write(package.join("volumes.txt"), "0000000000000000.r818jobs\n").unwrap();
    let bytes = std::fs::read(&published).unwrap();
    let resumed = s.prepare_stream(&package, o).unwrap();
    assert!(resumed.complete);
    assert_eq!(resumed.newly_prepared, 0);
    assert_eq!(resumed.new_volumes, 1);
    assert_eq!(std::fs::read(published).unwrap(), bytes);
    assert_eq!(
        std::fs::read_to_string(package.join("volumes.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(!package.join("index.pending").exists());
    let output = t.0.join("results.r818db");
    solve_bundle(volumes(&package).remove(0), None, &output, packed_worker()).unwrap();
    assert_eq!(
        s.ingest_bundle(volumes(&package).remove(0), output, work())
            .unwrap()
            .applied,
        1
    );
}
#[test]
fn streaming_preparation_rejects_malformed_checkpoint_counters_before_truncating_files() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.run(WorkLimits {
        work: 1,
        batch_states: 1,
        ..work()
    })
    .unwrap();
    let package = t.0.join("stream");
    let mut o = streaming_options();
    o.export.volume_bytes = 4096;
    s.prepare_stream(&package, o.clone()).unwrap();
    let path = package.join("preparation.r818db");
    let bytes = std::fs::read(package.join("data.pending")).unwrap();
    let (context, cp) = {
        let db = redb::Database::open(&path).unwrap();
        let tx = db.begin_read().unwrap();
        let t = tx
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_preparation_v1",
            ))
            .unwrap();
        (
            t.get(0).unwrap().unwrap().value().to_vec(),
            t.get(1).unwrap().unwrap().value().to_vec(),
        )
    };
    let write = |value: &[u8]| {
        let db = redb::Database::open(&path).unwrap();
        let tx = db.begin_write().unwrap();
        {
            tx.open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_preparation_v1",
            ))
            .unwrap()
            .insert(1, value)
            .unwrap();
        }
        tx.commit().unwrap();
    };
    for offset in [
        8, 9, 10, 11, 12, 13, 16, 24, 32, 40, 48, 88, 96, 208, 216, 224, 240, 256, 272, 536,
    ] {
        let mut bad = cp.clone();
        if offset < 16 || offset == 272 {
            bad[offset] ^= 1;
        } else if offset == 96 {
            bad[offset] = 255;
        } else {
            bad[offset..offset + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        }
        let crc = checksum::update(checksum::update(0, &context), &bad[..632]);
        bad[632..].copy_from_slice(&crc.to_le_bytes());
        write(&bad);
        assert!(
            s.prepare_stream(&package, o.clone()).is_err(),
            "accepted checkpoint offset {offset}"
        );
        assert_eq!(std::fs::read(package.join("data.pending")).unwrap(), bytes);
        write(&cp);
    }
    let data = std::fs::OpenOptions::new()
        .write(true)
        .open(package.join("data.pending"))
        .unwrap();
    data.set_len(bytes.len() as u64 - 1).unwrap();
    drop(data);
    assert!(s.prepare_stream(&package, o.clone()).is_err());
    std::fs::write(package.join("data.pending"), bytes).unwrap();
    o.seal_copy_bytes = 1024;
    assert!(s.prepare_stream(&package, o).unwrap().complete);
}

fn retired_marker(input: &Path) -> PathBuf {
    let mut name = input.file_name().unwrap().to_os_string();
    name.push(".retired");
    input.with_file_name(name)
}

#[test]
fn retirement_requires_source_receipts_and_resumes_each_unlink_without_changing_scores() {
    for packed in [false, true] {
        let t = Temp::new();
        let mut s = source(&t, Normalization::CapturePrefixes, 64);
        let package = t.0.join("terminal");
        let output = t.0.join("result");
        let input = if packed {
            s.export_job_bundles(&package, packed_options()).unwrap();
            volumes(&package).remove(0)
        } else {
            s.export_jobs(&package, options(2)).unwrap();
            jobs(&package).remove(0)
        };
        if packed {
            solve_bundle(&input, None, &output, packed_worker()).unwrap();
        } else {
            solve_job(&input, None, &output, worker()).unwrap();
        }
        let retire = |s: &PositionStore, output: &Path, o| {
            if packed {
                s.retire_bundle(&input, output, o)
            } else {
                s.retire_job(&input, output, o)
            }
        };
        assert!(retire(&s, &output, RetireOptions::default()).is_err());
        assert!(input.exists() && output.exists() && !retired_marker(&input).exists());
        if packed {
            s.ingest_bundle(&input, &output, work()).unwrap();
        } else {
            s.ingest_job(&input, &output, work()).unwrap();
        }
        let before = s.status().unwrap();
        let dry = retire(
            &s,
            &output,
            RetireOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dry.dry_run && !dry.complete && !dry.marker_saved);
        assert_eq!(dry.remaining_files, 2);
        assert_eq!(dry.removed_bytes, 0);
        assert!(!retired_marker(&input).exists());
        for o in [
            RetireOptions {
                time: Some(Duration::ZERO),
                ..Default::default()
            },
            RetireOptions {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            },
            RetireOptions {
                max_files: 3,
                ..Default::default()
            },
        ] {
            assert!(retire(&s, &output, o).is_err());
            assert!(input.exists() && output.exists() && !retired_marker(&input).exists());
        }
        let prepared = retire(
            &s,
            &output,
            RetireOptions {
                max_files: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(prepared.marker_saved && !prepared.complete);
        assert_eq!(prepared.remaining_files, 2);
        assert_eq!(prepared.stopped, Stop::IoBudget);
        assert!(input.exists() && output.exists());
        let marker = retired_marker(&input);
        let valid = std::fs::read(&marker).unwrap();
        let input_bytes = std::fs::read(&input).unwrap();
        // A marker alone cannot authorize cleanup in an unrelated source with
        // the same board/normalization identity but no ingestion receipts.
        let other = Temp::new();
        let other_source = source(&other, Normalization::CapturePrefixes, 64);
        assert!(retire(&other_source, &output, RetireOptions::default()).is_err());
        for offset in [0, 8, 16, 200, 528, 624, 632, valid.len() - 1] {
            let mut broken = valid.clone();
            broken[offset] ^= 0x80;
            std::fs::write(&marker, broken).unwrap();
            assert!(retire(&s, &output, RetireOptions::default()).is_err());
            assert!(input.exists() && output.exists());
        }
        std::fs::write(&marker, &valid).unwrap();
        assert!(retire(&s, &t.0.join("different-result"), RetireOptions::default()).is_err());
        drop(s);
        s = PositionStore::open(t.db(), open()).unwrap();
        let one = retire(
            &s,
            &output,
            RetireOptions {
                max_files: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!one.complete && one.marker_saved);
        assert_eq!(one.remaining_files, 1);
        assert_eq!(one.removed_files, 1);
        assert!(input.exists() && !output.exists());
        drop(s);
        s = PositionStore::open(t.db(), open()).unwrap();
        let last = retire(&s, &output, RetireOptions::default()).unwrap();
        assert!(last.complete && last.marker_saved);
        assert_eq!(last.removed_files, 1);
        assert_eq!(one.removed_bytes + last.removed_bytes, dry.remaining_bytes);
        assert!(!input.exists() && !output.exists());
        let replay = retire(&s, &output, RetireOptions::default()).unwrap();
        assert!(replay.complete && replay.marker_saved);
        assert_eq!(replay.removed_files, 0);
        assert_eq!(replay.removed_bytes, 0);
        let after = s.status().unwrap();
        assert_eq!(
            (
                after.phase,
                after.states,
                after.solved,
                after.verified,
                after.transitions
            ),
            (
                before.phase,
                before.states,
                before.solved,
                before.verified,
                before.transitions
            )
        );
        assert!(s.probe(s.root_graph()).is_err());
        // Even recreating byte-identical data at the old name is a new file:
        // the completed marker must preserve it instead of unlinking it.
        std::fs::write(&input, &input_bytes).unwrap();
        assert!(retire(&s, &output, RetireOptions::default()).is_err());
        assert_eq!(std::fs::read(&input).unwrap(), input_bytes);
        s.restart_solving(false).unwrap();
        assert!(retire(&s, &output, RetireOptions::default()).is_err());
        assert!(input.exists());
        assert_eq!(s.run(work()).unwrap().status.root_future_margin, Some(2));
    }
}

#[test]
fn retired_transport_still_yields_every_small_value_and_action_with_both_normalizations() {
    for (policy, hash, bits) in [
        (Normalization::None, 64, 2),
        (Normalization::CapturePrefixes, 0, 0),
    ] {
        let t = Temp::new();
        let s = pipeline_retiring(&t, policy, hash, bits, false, true);
        assert_eq!(s.status().unwrap().root_future_margin, Some(2));
        let t = Temp::new();
        let s = source(&t, policy, hash);
        let s = packed_pipeline_retiring(&t, s, 0, false, true);
        assert_eq!(s.status().unwrap().root_future_margin, Some(2));
    }
}

#[test]
fn retirement_preserves_changed_survivors_and_rejects_symlinks_and_missing_unmarked_data() {
    for packed in [false, true] {
        let t = Temp::new();
        let s = source(&t, Normalization::CapturePrefixes, 64);
        let package = t.0.join("terminal");
        let result = t.0.join("result");
        let input = if packed {
            s.export_job_bundles(&package, packed_options()).unwrap();
            let input = volumes(&package).remove(0);
            solve_bundle(&input, None, &result, packed_worker()).unwrap();
            s.ingest_bundle(&input, &result, work()).unwrap();
            input
        } else {
            s.export_jobs(&package, options(2)).unwrap();
            let input = jobs(&package).remove(0);
            solve_job(&input, None, &result, worker()).unwrap();
            s.ingest_job(&input, &result, work()).unwrap();
            input
        };
        let retire = |o| {
            if packed {
                s.retire_bundle(&input, &result, o)
            } else {
                s.retire_job(&input, &result, o)
            }
        };
        #[cfg(unix)]
        {
            let kept = t.0.join("kept-input");
            std::fs::rename(&input, &kept).unwrap();
            std::os::unix::fs::symlink(&kept, &input).unwrap();
            assert!(retire(RetireOptions::default()).is_err());
            assert!(kept.exists() && result.exists());
            std::fs::remove_file(&input).unwrap();
            std::fs::rename(kept, &input).unwrap();
        }
        let kept = t.0.join("moved-input");
        std::fs::rename(&input, &kept).unwrap();
        assert!(retire(RetireOptions::default()).is_err());
        assert!(result.exists() && !retired_marker(&input).exists());
        std::fs::rename(&kept, &input).unwrap();
        retire(RetireOptions {
            max_files: 0,
            ..Default::default()
        })
        .unwrap();
        let original = std::fs::read(&input).unwrap();
        let mut changed = original.clone();
        changed[0] ^= 1;
        std::fs::write(&input, &changed).unwrap();
        assert!(retire(RetireOptions::default()).is_err());
        assert!(result.exists()); // both files preflight before either unlink
        assert_eq!(std::fs::read(&input).unwrap(), changed);
    }
}

fn completed_options() -> PrepareOptions {
    let mut o = streaming_options();
    o.export.jobs.work = work();
    o.export.volume_bytes = 4096;
    o.seal_copy_bytes = 1 << 20;
    o
}
fn legacy_completed(package: &Path) -> Vec<u8> {
    // Reconstruct a checkpoint written by the previous release, preserving
    // the exact context and final counters rather than regenerating inputs.
    let path = package.join("preparation.r818db");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"R818PC01");
    assert_eq!(bytes.len(), 1040);
    let staged = package.join("legacy.r818db");
    let db = redb::Database::create(&staged).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut table = tx
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_preparation_v1",
            ))
            .unwrap();
        table.insert(0, &bytes[16..400]).unwrap();
        table.insert(1, &bytes[400..]).unwrap();
    }
    tx.commit().unwrap();
    drop(db);
    std::fs::rename(staged, path).unwrap();
    bytes
}

#[test]
fn completed_preparation_replaces_legacy_journals_and_replays_after_inputs_retire() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("completed");
    let o = completed_options();
    let first = s.prepare_stream(&package, o.clone()).unwrap();
    assert!(first.complete && first.reclaimed_journal_bytes > 0);
    assert_eq!(first.journal_bytes, 1040);
    let snapshots = volumes(&package)
        .iter()
        .map(|p| (p.clone(), std::fs::read(p).unwrap()))
        .collect::<Vec<_>>();
    let completed = legacy_completed(&package);
    let before = s.status().unwrap();
    let old_bytes = package.join("preparation.r818db").metadata().unwrap().len();
    let mut stopped = o.clone();
    stopped.export.jobs.work.cancel = Some(Arc::new(AtomicBool::new(true)));
    assert!(s.prepare_stream(&package, stopped).is_err());
    assert_eq!(
        package.join("preparation.r818db").metadata().unwrap().len(),
        old_bytes
    );
    let r = s.prepare_stream(&package, o.clone()).unwrap();
    assert!(r.complete && r.progressed && r.reclaimed_journal_bytes > 0);
    assert_eq!((r.newly_prepared, r.commits, r.attempted_work), (0, 0, 0));
    assert_eq!(
        std::fs::read(package.join("preparation.r818db")).unwrap(),
        completed
    );
    assert_eq!(s.status().unwrap().solved, before.solved);
    for (path, bytes) in &snapshots {
        assert_eq!(&std::fs::read(path).unwrap(), bytes);
        let result = path.with_extension("results");
        assert!(
            solve_bundle(path, None, &result, packed_worker())
                .unwrap()
                .complete
        );
        assert!(s.ingest_bundle(path, &result, work()).unwrap().complete);
        assert!(
            s.retire_bundle(path, result, RetireOptions::default())
                .unwrap()
                .complete
        );
    }
    let r = s.prepare_stream(&package, o).unwrap();
    assert!(r.complete && !r.progressed);
    assert_eq!(
        (r.newly_prepared, r.commits, r.reclaimed_journal_bytes),
        (0, 0, 0)
    );
    assert_eq!(
        std::fs::read(package.join("preparation.r818db")).unwrap(),
        completed
    );
}

#[test]
fn completed_preparation_rejects_corruption_incomplete_records_layout_and_epoch_changes() {
    let t = Temp::new();
    let mut s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("completed");
    let o = completed_options();
    assert!(s.prepare_stream(&package, o.clone()).unwrap().complete);
    let path = package.join("preparation.r818db");
    let bytes = std::fs::read(&path).unwrap();
    let manifest = std::fs::read(package.join("manifest.json")).unwrap();
    let staging = package.join("data.pending");
    std::fs::write(&staging, b"uncommitted staging").unwrap();
    let mut malformed = vec![bytes[..500].to_vec(), [bytes.clone(), vec![0]].concat()];
    for index in [0, 8, 12, 160, 398, 416, 1039] {
        let mut bad = bytes.clone();
        bad[index] ^= 1;
        malformed.push(bad);
    }
    let mut unfinished = bytes.clone();
    unfinished[408] = 0;
    let crc = checksum::update(
        checksum::update(0, &unfinished[16..400]),
        &unfinished[400..1032],
    );
    unfinished[1032..].copy_from_slice(&crc.to_le_bytes());
    malformed.push(unfinished);
    for bad in malformed {
        std::fs::write(&path, &bad).unwrap();
        assert!(s.prepare_stream(&package, o.clone()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bad);
        assert_eq!(std::fs::read(&staging).unwrap(), b"uncommitted staging");
        assert_eq!(
            std::fs::read(package.join("manifest.json")).unwrap(),
            manifest
        );
    }
    std::fs::write(&path, &bytes).unwrap();
    let mut other = o.clone();
    other.export.jobs.task_states += 1;
    assert!(s.prepare_stream(&package, other).is_err());
    assert!(staging.exists());
    // A different source identity cannot adopt this compact checkpoint.
    let other = Temp::new();
    let unrelated = source(&other, Normalization::CapturePrefixes, 0);
    assert!(unrelated.prepare_stream(&package, o.clone()).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(s.prepare_stream(&package, o.clone()).unwrap().complete);
    assert!(!staging.exists());
    s.restart_solving(false).unwrap();
    assert!(s.prepare_stream(&package, o).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn completed_preparation_survives_process_exit_on_both_sides_of_atomic_replacement() {
    const VARIABLE: &str = "R818_COMPLETED_PREPARATION_CRASH";
    if let Some(root) = std::env::var_os(VARIABLE) {
        use std::io::Write;
        let root = PathBuf::from(root);
        let path = root.join("preparation.r818db");
        let bytes = std::fs::read(root.join("expected-completed")).unwrap();
        let mode = std::env::var("R818_COMPLETED_PREPARATION_PHASE").unwrap();
        let mut staged = std::fs::File::create(root.join("completed.pending")).unwrap();
        staged
            .write_all(if mode == "partial" {
                &bytes[..500]
            } else {
                &bytes
            })
            .unwrap();
        staged.sync_all().unwrap();
        drop(staged);
        if mode == "renamed" {
            std::fs::rename(root.join("completed.pending"), path).unwrap();
            // Exit before directory fsync or destructors. Either durable name
            // must retain exactly the same complete preparation metadata.
        }
        std::process::exit(0);
    }
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("completed");
    let o = completed_options();
    assert!(s.prepare_stream(&package, o.clone()).unwrap().complete);
    for mode in ["partial", "staged", "renamed"] {
        let expected = legacy_completed(&package);
        std::fs::write(package.join("expected-completed"), &expected).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "completed_preparation_survives_process_exit_on_both_sides_of_atomic_replacement",
                "--nocapture",
            ])
            .env(VARIABLE, &package)
            .env("R818_COMPLETED_PREPARATION_PHASE", mode)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let r = s.prepare_stream(&package, o.clone()).unwrap();
        assert!(r.complete);
        assert_eq!((r.newly_prepared, r.commits, r.attempted_work), (0, 0, 0));
        assert_eq!(r.journal_bytes, 1040);
        assert_eq!(
            std::fs::read(package.join("preparation.r818db")).unwrap(),
            expected
        );
    }
}

#[test]
fn completed_preparation_serializes_concurrent_producers_and_rejects_leaf_symlinks() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let package = t.0.join("completed");
    let reports = std::thread::scope(|scope| {
        let a = scope.spawn(|| s.prepare_stream(&package, completed_options()).unwrap());
        let b = scope.spawn(|| s.prepare_stream(&package, completed_options()).unwrap());
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert!(
        reports
            .iter()
            .all(|r| r.complete && r.journal_bytes == 1040)
    );
    assert_eq!(
        reports
            .iter()
            .filter(|r| r.reclaimed_journal_bytes > 0)
            .count(),
        1
    );
    assert_eq!(reports.iter().filter(|r| !r.progressed).count(), 1);
    #[cfg(unix)]
    {
        let path = package.join("preparation.r818db");
        let saved = package.join("saved-checkpoint");
        std::fs::rename(&path, &saved).unwrap();
        std::os::unix::fs::symlink(&saved, &path).unwrap();
        let bytes = std::fs::read(&saved).unwrap();
        assert!(s.prepare_stream(&package, completed_options()).is_err());
        assert_eq!(std::fs::read(&saved).unwrap(), bytes);
    }
}
