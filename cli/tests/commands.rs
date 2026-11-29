use std::{
    io::Write,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_shark"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn material_switches_report_proof_work_and_preserve_the_small_game_value() {
    for (flags, enabled) in [
        (vec![], true),
        (vec!["--no-material-bounds"], false),
        (vec!["--no-material-bounds", "--material-bounds"], true),
    ] {
        let mut args = vec!["analyze", "--size", "2", "--unlimited", "--json"];
        args.extend(flags);
        let output = run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("\"exact\":true") && text.contains("\"future_margin\":2"));
        assert!(text.contains(&format!("\"material_bounds\":{enabled}")));
        if enabled {
            assert!(!text.contains("\"material_cutoffs\":0"));
        } else {
            assert!(text.contains("\"material_cutoffs\":0"));
            assert!(text.contains("\"material_cache_hits\":0"));
        }
    }
}

#[test]
fn opened_chain_control_is_proved_by_the_default_engine_without_search_depth() {
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples");
    for (name, moves, value, best) in [
        ("five-chains.r818", vec!["BA"], 9, "BC"),
        ("handout.r818", vec![], 3, "BK"),
    ] {
        let path = examples.join(name);
        let mut args = vec![
            "analyze",
            "--load",
            path.to_str().unwrap(),
            "--depth",
            "0",
            "--nodes",
            "1",
            "--json",
        ];
        args.extend(moves);
        let output = run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("\"exact\":true"));
        assert!(text.contains("\"nodes\":1"));
        assert!(text.contains("\"chain_hits\":1"));
        assert!(text.contains(&format!("\"future_margin\":{value}")));
        assert!(text.contains(&format!("\"best_move\":\"{best}\"")));
    }
}

#[test]
fn mixed_short_and_long_chains_are_proved_at_zero_depth_with_bounded_work() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/mixed-chains.r818");
    let args = [
        "analyze",
        "--load",
        path.to_str().unwrap(),
        "--depth",
        "0",
        "--nodes",
        "10000",
        "--tt-mb",
        "2",
        "--json",
    ];
    let output = run(&args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"exact\":true"));
    assert!(text.contains("\"future_margin\":7"));
    assert!(text.contains("\"best_move\":\"AB\""));
    assert!(!text.contains("\"component_nodes\":0"));
    assert!(!text.contains("\"component_hits\":0"));

    let mut baseline = args.to_vec();
    baseline.push("--no-component-endings");
    let output = run(&baseline);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"exact\":false"));
    assert!(text.contains("\"component_nodes\":0"));
    assert!(text.contains("\"stop\":\"depth_limit\""));
}

#[test]
fn tactical_extension_proves_junctions_without_claiming_quiet_positions_exact() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/three-arms.r818");
    for q in ["0", "2", "8"] {
        let output = run(&[
            "analyze",
            "--load",
            path.to_str().unwrap(),
            "--depth",
            "0",
            "--quiescence-plies",
            q,
            "--nodes",
            "10000",
            "--tt-mb",
            "2",
            "--json",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        if q == "0" {
            assert!(text.contains("\"exact\":false"));
            assert!(text.contains("\"quiescence_nodes\":0"));
        } else if q == "2" {
            // Matching the eventual proved score is insufficient: this
            // extension still reaches an unresolved horizon in another line.
            assert!(text.contains("\"exact\":false"));
            assert!(text.contains("\"future_margin\":3"));
            assert!(text.contains("\"best_move\":\"CF\""));
        } else {
            assert!(text.contains("\"exact\":true"));
            assert!(text.contains("\"future_margin\":3"));
            assert!(text.contains("\"best_move\":\"CF\""));
            assert!(text.contains("\"quiescence_plies\":8"));
            assert!(!text.contains("\"quiescence_nodes\":0"));
        }
    }
    let output = run(&[
        "analyze",
        "--depth",
        "0",
        "--quiescence-plies",
        "8",
        "--json",
    ]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"exact\":false"));
    assert!(text.contains("\"quiescence_nodes\":0"));
    assert!(
        !run(&["analyze", "--quiescence-plies", "61"])
            .status
            .success()
    );
}

#[test]
fn move_ordering_selects_a_legal_fallback_and_preserves_work_limits() {
    for (mode, best) in [("natural", "AB"), ("center", "EF")] {
        let output = run(&["analyze", "--move-order", mode, "--nodes", "0", "--json"]);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(&format!("\"move_ordering\":\"{mode}\"")));
        assert!(text.contains(&format!("\"best_move\":\"{best}\"")));
        assert!(text.contains("\"exact\":false"));
        assert!(text.contains("\"nodes\":0"));
    }
    assert!(
        !run(&["analyze", "--move-order", "unknown"])
            .status
            .success()
    );
}

#[test]
fn corner_symmetry_cli_reduces_small_proof_work_without_changing_the_value() {
    let mut nodes = Vec::new();
    for (flag, enabled) in [("--no-corner-symmetry", false), ("--corner-symmetry", true)] {
        let output = run(&[
            "analyze",
            "--size",
            "2",
            "--unlimited",
            "--tt-mb",
            "2",
            flag,
            "--json",
        ]);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("\"exact\":true"));
        assert!(text.contains("\"future_margin\":2"));
        assert!(text.contains(&format!("\"corner_symmetry\":{enabled}")));
        if enabled {
            assert!(!text.contains("\"corner_pruned\":0"));
        } else {
            assert!(text.contains("\"corner_pruned\":0"));
        }
        let digits: String = text
            .split("\"nodes\":")
            .nth(1)
            .unwrap()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        nodes.push(digits.parse::<u64>().unwrap());
    }
    assert!(nodes[1] < nodes[0]);
    let output = run(&["analyze", "--corner-symmetry", "--nodes", "0", "--json"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"nodes\":0"));
    assert!(text.contains("\"exact\":false"));
    assert!(text.contains("\"corner_pruned\":0"));
}

#[test]
fn dual_cache_bounds_preserve_small_proofs_and_report_only_proved_joins() {
    for (flag, enabled) in [("--no-dual-bounds", false), ("--dual-bounds", true)] {
        let output = run(&[
            "analyze",
            "--size",
            "2",
            "--tt-mb",
            "2",
            "--unlimited",
            flag,
            "--json",
        ]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("\"exact\":true") && text.contains("\"future_margin\":2"));
        assert!(text.contains("\"table_bytes\":2097152"));
        assert!(text.contains(&format!("\"dual_bounds\":{enabled}")));
        if enabled {
            assert!(!text.contains("\"bound_merges\":0"));
            assert!(!text.contains("\"dual_hits\":0"));
        } else {
            assert!(text.contains("\"bound_merges\":0") && text.contains("\"dual_hits\":0"));
        }
    }
    let output = run(&["analyze", "--dual-bounds", "--nodes", "0", "--json"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"exact\":false") && text.contains("\"nodes\":0"));
    assert!(text.contains("\"bound_merges\":0") && text.contains("\"dual_hits\":0"));
}

#[test]
fn principal_variation_search_preserves_cli_proofs_and_reports_bounded_scout_work() {
    for flag in [None, Some("--pvs"), Some("--no-pvs")] {
        let enabled = flag != Some("--no-pvs");
        let mut args = vec![
            "analyze",
            "--size",
            "2",
            "--tt-mb",
            "2",
            "--unlimited",
            "--json",
        ];
        if let Some(flag) = flag {
            args.push(flag);
        }
        let output = run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("\"exact\":true") && text.contains("\"future_margin\":2"));
        assert!(text.contains("\"table_bytes\":2097152"));
        assert!(text.contains(&format!("\"principal_variation_search\":{enabled}")));
        if enabled {
            assert!(!text.contains("\"scout_searches\":0"));
        } else {
            assert!(
                text.contains("\"scout_searches\":0") && text.contains("\"scout_researches\":0")
            );
        }
    }
    let output = run(&["analyze", "--nodes", "0", "--json"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\"principal_variation_search\":true"));
    assert!(text.contains("\"exact\":false") && text.contains("\"nodes\":0"));
    assert!(text.contains("\"scout_searches\":0") && text.contains("\"scout_researches\":0"));
}

#[test]
fn replay_protocol_and_import_validation() {
    let replay = run(&["replay", "--json", "haa", "vaa", "hba", "vab"]);
    assert!(replay.status.success());
    let text = String::from_utf8(replay.stdout).unwrap();
    assert_eq!(text.lines().count(), 5);
    let last = text.lines().last().unwrap();
    assert!(last.contains("\"move\":\"BC\""));
    assert!(last.contains("\"captures\":1"));
    assert!(last.contains("\"scores\":[0,1]"));
    assert!(last.contains("\"corner\":\"fff0\""));

    let imported = run(&[
        "board",
        "--json",
        "--shark",
        "ffffff:fff0:fffff",
        "--scores",
        "0,1",
        "--turn",
        "1",
    ]);
    assert!(imported.status.success());
    assert!(
        String::from_utf8(imported.stdout)
            .unwrap()
            .contains("\"to_move\":1")
    );
    for args in [
        vec!["board", "--shark", "ffffff:fff0:fffff"],
        vec!["board", "--size", "2", "KJ"],
        vec!["replay", "AB", "AB"],
        vec!["analyze", "--depth", "61"],
        vec!["board", "--unknown"],
        vec!["board", "--size"],
    ] {
        let output = run(&args);
        assert!(!output.status.success(), "accepted {args:?}");
        assert!(String::from_utf8(output.stderr).unwrap().contains("shark:"));
    }
}

#[test]
fn analysis_distinguishes_bounded_estimates_from_proven_results() {
    let estimate = run(&["analyze", "--nodes", "0", "--json"]);
    assert!(estimate.status.success());
    let text = String::from_utf8(estimate.stdout).unwrap();
    assert!(text.contains("\"nodes\":0"));
    assert!(text.contains("\"exact\":false"));
    assert!(text.contains("\"stop\":\"node_limit\""));
    let solved = run(&["analyze", "--size", "2", "--unlimited", "--json"]);
    assert!(solved.status.success());
    let text = String::from_utf8(solved.stdout).unwrap();
    assert!(text.contains("\"exact\":true"));
    assert!(text.contains("\"future_margin\":2"));
}

#[test]
fn experimental_root_ordering_keeps_neutral_values_budgets_and_interactive_hints() {
    let baseline = run(&["analyze", "--nodes", "0", "--json"]);
    assert!(baseline.status.success());
    let text = String::from_utf8(baseline.stdout).unwrap();
    assert!(text.contains("\"root_ordering\":\"natural\""));
    assert!(text.contains("\"root_order_evaluations\":0"));
    for mode in ["rounded", "fine"] {
        let estimate = run(&[
            "analyze",
            "--root-order",
            mode,
            "--depth",
            "2",
            "--nodes",
            "5000",
            "--tt-mb",
            "0",
            "--json",
        ]);
        assert!(estimate.status.success());
        let text = String::from_utf8(estimate.stdout).unwrap();
        assert!(text.contains(&format!("\"root_ordering\":\"{mode}\"")));
        assert!(text.contains("\"root_order_evaluations\":56"));
        assert!(text.contains("\"evaluation\":\"neutral\""));
        assert!(text.contains("\"future_margin\":0") && text.contains("\"exact\":false"));
        let exact = run(&[
            "analyze",
            "--size",
            "2",
            "--root-order",
            mode,
            "--unlimited",
            "--json",
        ]);
        assert!(exact.status.success());
        let text = String::from_utf8(exact.stdout).unwrap();
        assert!(text.contains("\"exact\":true") && text.contains("\"future_margin\":2"));
        let stopped = run(&["analyze", "--root-order", mode, "--nodes", "0", "--json"]);
        assert!(stopped.status.success());
        let text = String::from_utf8(stopped.stdout).unwrap();
        assert!(text.contains("\"root_order_evaluations\":0"));
        assert!(text.contains("\"nodes\":0") && text.contains("\"exact\":false"));
        let mut child = Command::new(env!("CARGO_BIN_EXE_shark"))
            .args([
                "play",
                "--human",
                "both",
                "--root-order",
                mode,
                "--nodes",
                "2000",
                "--tt-mb",
                "0",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"hint\nquit\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success() && output.stderr.is_empty());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains(&format!("Root ordering: {mode};"))
        );
    }
    for args in [
        vec!["analyze", "--root-order", "unknown"],
        vec!["analyze", "--root-order"],
    ] {
        assert!(!run(&args).status.success());
    }
}

#[test]
fn interactive_save_reload_and_redo_preserve_the_game() {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "romans818-cli-{}-{}.r818",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut child = Command::new(env!("CARGO_BIN_EXE_shark"))
        .args(["play", "--human", "both", "--nodes", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let commands = format!(
        "AB\nBA\nCB\nBC\nundo\nsave {}\nnew 2\nload {}\nredo\nquit\n",
        path.display(),
        path.display()
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(commands.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("0–1; player 1 to move; 56 edges left"));
    let loaded = run(&["board", "--load", path.to_str().unwrap(), "--json"]);
    assert!(loaded.status.success());
    let json = String::from_utf8(loaded.stdout).unwrap();
    assert!(json.contains("\"scores\":[0,0]"));
    assert!(json.contains("\"corner\":\"fff8\""));
    // A failed replay must not overwrite a pre-existing saved game.
    let before = std::fs::read(&path).unwrap();
    let invalid = run(&["board", "--save", path.to_str().unwrap(), "AB", "AB"]);
    assert!(!invalid.status.success());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn undo_pauses_automatic_replies_so_redo_history_can_be_inspected() {
    let path = std::env::temp_dir().join(format!("romans818-undo-{}.r818", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_shark"))
        .args(["play", "--nodes", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("AB\nundo\nsave {}\nquit\n", path.display()).as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let saved = std::fs::read_to_string(&path).unwrap();
    let game = shark_engine::Game::from_record(&saved).unwrap();
    assert_eq!(game.history().count(), 1);
    assert_eq!(game.redo_moves().count(), 1);
    std::fs::remove_file(path).unwrap();
}
