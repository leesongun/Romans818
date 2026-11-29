use redb::ReadableTable;
use shark_engine::{
    BoardSize, Player, Position, SearchLimits, Searcher,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{OpenLimits, Phase, Stop, Store, WorkLimits};
use std::{
    collections::HashMap,
    path::PathBuf,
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
        let path = std::env::temp_dir().join(format!(
            "r818-external-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn file(&self) -> PathBuf {
        self.0.join("graphs.r818db")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn open_limits() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..OpenLimits::default()
    }
}
fn limits() -> WorkLimits {
    WorkLimits {
        states: 10_000,
        work: 10_000,
        transitions: 500_000,
        time: None,
        batch_states: 17,
        cancel: None,
    }
}
fn position(size: BoardSize, drawn: u64) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    p
}
fn full_score(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let mut value = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for mv in p.legal_moves() {
        let mut child = p;
        child.play(mv).unwrap();
        let v = full_score(child, memo);
        value = if p.player() == Player::Zero {
            value.max(v)
        } else {
            value.min(v)
        };
    }
    memo.insert(key, value);
    value
}

#[test]
fn disk_frontiers_values_and_actions_match_independent_minimax_on_every_small_mask() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = HashMap::new();
    for (policy, count) in [
        (Normalization::None, 192),
        (Normalization::CapturePrefixes, 94),
    ] {
        let temp = Temp::new();
        let store = Store::create(
            temp.file(),
            Graph::from_drawn(size, 0).unwrap(),
            policy,
            open_limits(),
        )
        .unwrap();
        let result = store.run(limits()).unwrap();
        assert_eq!(result.stopped, Stop::Complete);
        assert_eq!(result.status.phase, Phase::Complete);
        assert_eq!(result.status.states, count);
        assert_eq!(result.status.expanded, count);
        assert_eq!(result.status.solved, count);
        assert_eq!(result.status.verified, count);
        assert_eq!(result.status.root_future_margin, Some(2));
        assert_eq!(result.status.cache_bytes, 1 << 20);
        for drawn in 0..=size.edge_mask() {
            let p = position(size, drawn);
            let expected = full_score(p, &mut reference);
            let probe = store.probe(Graph::from_position(p)).unwrap().unwrap();
            let projected = p.margin()
                + if p.player() == Player::Zero {
                    probe.value
                } else {
                    -probe.value
                };
            assert_eq!(projected, expected, "{policy:?}, {drawn:x}");
            if let Some(action) = probe.best {
                let mv = physical_action(p, action).unwrap();
                let mut next = p;
                next.play(mv).unwrap();
                assert_eq!(
                    full_score(next, &mut reference),
                    expected,
                    "{mv} at {drawn:x}"
                );
            }
        }
        if policy == Normalization::CapturePrefixes {
            let large = BoardSize::FIVE;
            let mut remaining = 0u64;
            for row in 0..5 {
                for col in [1, 3, 5] {
                    remaining |= 1
                        << shark_engine::Move::new(2 * row + 1, 2 * col)
                            .unwrap()
                            .index(large)
                            .unwrap();
                }
            }
            let p = position(large, large.edge_mask() ^ remaining);
            let probe = store.probe(Graph::from_position(p)).unwrap().unwrap();
            assert_eq!(probe.value, 25);
            assert_eq!(probe.prefix_captures, 25);
            assert!(
                p.preview(physical_action(p, probe.best.unwrap()).unwrap())
                    .unwrap()
                    .captures()
                    > 0
            );
        }
        let source = Arc::new(store);
        let result = Searcher::new(size, 0)
            .unwrap()
            .with_graph_source(source)
            .analyze(
                Position::new(size),
                SearchLimits {
                    time: None,
                    nodes: Some(1),
                    depth: 0,
                    cancel: None,
                },
            )
            .unwrap();
        assert!(result.exact);
        assert_eq!(result.value, 2);
        assert_eq!(result.reduced_hits, 1);
    }
}

#[test]
fn resource_stops_leave_atomic_checkpoints_and_resume_across_every_phase() {
    let temp = Temp::new();
    let root = Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap();
    let store = Store::create(
        temp.file(),
        root,
        Normalization::CapturePrefixes,
        open_limits(),
    )
    .unwrap();
    for (change, reason) in [
        (0, Stop::StateBudget),
        (1, Stop::TransitionBudget),
        (2, Stop::WorkBudget),
        (3, Stop::TimeLimit),
        (4, Stop::Cancelled),
    ] {
        let mut cap = limits();
        match change {
            0 => cap.states = 1,
            1 => cap.transitions = 1,
            2 => cap.work = 0,
            3 => cap.time = Some(Duration::ZERO),
            _ => cap.cancel = Some(Arc::new(AtomicBool::new(true))),
        }
        let report = store.run(cap).unwrap();
        assert_eq!(report.stopped, reason);
        assert_eq!(report.committed_work, 0);
        let status = store.status().unwrap();
        assert_eq!(status.states, 1);
        assert_eq!(status.expanded, 0);
        assert_eq!(status.transitions, 0);
        assert!(store.probe(root).is_err());
    }
    drop(store);
    let mut phases = std::collections::HashSet::new();
    loop {
        let store = Store::open(temp.file(), open_limits()).unwrap();
        let report = store
            .run(WorkLimits {
                work: 7,
                batch_states: 3,
                ..limits()
            })
            .unwrap();
        assert!(report.work <= 7);
        assert!(report.committed_work <= 7);
        phases.insert(report.status.phase.to_string());
        if report.stopped == Stop::Complete {
            assert_eq!(report.status.states, 94);
            assert_eq!(report.status.root_future_margin, Some(2));
            break;
        }
        assert_eq!(report.stopped, Stop::WorkBudget);
    }
    assert!(phases.contains("census") && phases.contains("solve") && phases.contains("verify"));
    let store = Store::open(temp.file(), open_limits()).unwrap();
    store.restart_verification().unwrap();
    let report = store
        .run(WorkLimits {
            work: 2,
            ..limits()
        })
        .unwrap();
    assert_eq!(report.status.verified, 2);
    assert_eq!(report.status.phase, Phase::Verify);
    assert!(store.probe(root).is_err());
    drop(store);
    let store = Store::open(temp.file(), open_limits()).unwrap();
    assert_eq!(store.run(limits()).unwrap().stopped, Stop::Complete);
    assert_eq!(store.probe(root).unwrap().unwrap().value, 2);
}

#[test]
fn normalized_score_offsets_cross_board_moves_and_configuration_guards_survive_reopen() {
    let temp = Temp::new();
    let size = BoardSize::FIVE;
    let p = position(size, size.edge_mask() ^ 0x0430_000f_9080_0000);
    let graph = Graph::from_position(p);
    let store = Store::create(
        temp.file(),
        graph,
        Normalization::CapturePrefixes,
        open_limits(),
    )
    .unwrap();
    assert_eq!(
        store.run(limits()).unwrap().status.root_future_margin,
        Some(5)
    );
    let value = store.probe(graph).unwrap().unwrap();
    assert_eq!(value.value, 5);
    assert_eq!(value.prefix_captures, 4);
    assert!(
        p.preview(physical_action(p, value.best.unwrap()).unwrap())
            .unwrap()
            .captures()
            > 0
    );
    drop(store);
    assert!(Store::create(temp.file(), graph, Normalization::None, open_limits()).is_err());
    assert!(
        Store::open(
            temp.file(),
            OpenLimits {
                canonical_branches: 0,
                ..open_limits()
            }
        )
        .is_err()
    );
    let store = Store::open(temp.file(), open_limits()).unwrap();
    assert_eq!(store.probe(graph).unwrap().unwrap().value, 5);
    let missing = Graph::from_drawn(size, 0).unwrap();
    assert!(store.probe(missing).unwrap().is_none());
    drop(store);
    let incomplete = temp.0.join("no-labels.r818db");
    assert!(
        Store::create(
            &incomplete,
            missing,
            Normalization::CapturePrefixes,
            OpenLimits {
                canonical_branches: 0,
                ..open_limits()
            }
        )
        .is_err()
    );
    assert!(!incomplete.exists());
}

#[test]
fn committed_checkpoints_survive_exit_without_destructors_and_uncommitted_rows_do_not_publish() {
    const VARIABLE: &str = "R818_TEST_STORE_CRASH_PATH";
    if let Some(path) = std::env::var_os(VARIABLE) {
        let root = Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap();
        let store =
            Store::create(&path, root, Normalization::CapturePrefixes, open_limits()).unwrap();
        assert_eq!(
            store
                .run(WorkLimits {
                    work: 1,
                    ..limits()
                })
                .unwrap()
                .committed_work,
            1
        );
        drop(store);
        let db = redb::Database::open(path).unwrap();
        let transaction = db.begin_write().unwrap();
        let mut states = transaction
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                "r818_graph_states_v1",
            ))
            .unwrap();
        // This structurally invalid extra row must disappear with the unfinished transaction.
        states
            .insert([255; 49].as_slice(), [1, 0, 255, 255].as_slice())
            .unwrap();
        std::process::exit(0);
    }
    let temp = Temp::new();
    let child=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","committed_checkpoints_survive_exit_without_destructors_and_uncommitted_rows_do_not_publish","--nocapture"]).env(VARIABLE,temp.file()).output().unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let store = Store::open(temp.file(), open_limits()).unwrap();
    assert_eq!(store.status().unwrap().expanded, 1);
    let result = store.run(limits()).unwrap();
    assert_eq!(result.status.states, 94);
    assert_eq!(result.status.root_future_margin, Some(2));
}

#[test]
fn valid_database_checksums_do_not_make_a_false_score_exact() {
    let temp = Temp::new();
    let graph = Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap();
    let store = Store::create(temp.file(), graph, Normalization::None, open_limits()).unwrap();
    store.run(limits()).unwrap();
    drop(store);
    let canonical = graph.canonicalize(256).key;
    let mut disk = vec![graph.edge_count()];
    for word in canonical.words() {
        disk.extend(word.to_be_bytes());
    }
    {
        let db = redb::Database::open(temp.file()).unwrap();
        let transaction = db.begin_write().unwrap();
        {
            let mut states = transaction
                .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                    "r818_graph_states_v1",
                ))
                .unwrap();
            let mut record = states
                .get(disk.as_slice())
                .unwrap()
                .unwrap()
                .value()
                .to_vec();
            record[1] = 0; // Legal parity/range, wrong minimax score; redb recomputes page checksums.
            states.insert(disk.as_slice(), record.as_slice()).unwrap();
        }
        transaction.commit().unwrap();
    }
    let store = Store::open(temp.file(), open_limits()).unwrap();
    assert!(
        store
            .probe(graph)
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    assert!(store.status().unwrap_err().to_string().contains("Bellman"));
    let result = Searcher::new(BoardSize::new(2).unwrap(), 0)
        .unwrap()
        .with_graph_source(Arc::new(store))
        .analyze(
            Position::new(BoardSize::new(2).unwrap()),
            SearchLimits {
                time: None,
                nodes: Some(1),
                depth: 0,
                cancel: None,
            },
        );
    assert!(result.unwrap_err().to_string().contains("Bellman"));
    let store = Store::open(temp.file(), open_limits()).unwrap();
    store.restart_verification().unwrap();
    assert!(
        store
            .run(limits())
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    assert_eq!(store.status().unwrap().phase, Phase::Verify);
}

#[test]
fn an_initialization_interrupted_before_its_first_commit_can_be_retried() {
    let temp = Temp::new();
    {
        let db = redb::Database::builder()
            .create_with_file_format_v3(true)
            .create(temp.file())
            .unwrap();
        let transaction = db.begin_write().unwrap();
        transaction
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_graph_meta_v1",
            ))
            .unwrap();
        transaction.abort().unwrap();
    }
    let store = Store::create(
        temp.file(),
        Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap(),
        Normalization::CapturePrefixes,
        open_limits(),
    )
    .unwrap();
    assert_eq!(
        store.run(limits()).unwrap().status.root_future_margin,
        Some(2)
    );
}

#[test]
fn increasing_labeling_work_preserves_fully_canonical_checkpoints_and_values() {
    let temp = Temp::new();
    let root = Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap();
    let mut store = Store::create(
        temp.file(),
        root,
        Normalization::CapturePrefixes,
        open_limits(),
    )
    .unwrap();
    let before = store
        .run(WorkLimits {
            work: 7,
            ..limits()
        })
        .unwrap();
    store.raise_labeling_limit(512).unwrap();
    assert_eq!(store.status().unwrap().expanded, before.status.expanded);
    assert_eq!(store.status().unwrap().states, before.status.states);
    assert!(store.raise_labeling_limit(256).is_err());
    drop(store);
    assert!(Store::open(temp.file(), open_limits()).is_err());
    let store = Store::open(
        temp.file(),
        OpenLimits {
            canonical_branches: 512,
            ..open_limits()
        },
    )
    .unwrap();
    let report = store.run(limits()).unwrap();
    assert_eq!(report.status.states, 94);
    assert_eq!(report.status.root_future_margin, Some(2));
    assert_eq!(store.probe(root).unwrap().unwrap().value, 2);

    // The anchored triangle needs one individualization, but cutting its
    // ground link exposes an unanchored triangle needing a larger allowance.
    // No child of that incomplete parent may leak into the durable frontier.
    let mut links = [0; 25];
    links[..3].copy_from_slice(&[6, 5, 3]);
    let mut ground = [0; 25];
    ground[0] = 1;
    let root = Graph::new(3, links, ground).unwrap();
    let file = temp.0.join("label-stop.r818db");
    let mut store = Store::create(
        file,
        root,
        Normalization::None,
        OpenLimits {
            canonical_branches: 1,
            ..open_limits()
        },
    )
    .unwrap();
    let stopped = store.run(limits()).unwrap();
    assert_eq!(stopped.stopped, Stop::LabelingBudget);
    assert_eq!(stopped.committed_work, 0);
    assert_eq!(stopped.status.states, 1);
    store.raise_labeling_limit(16).unwrap();
    assert_eq!(
        store.run(limits()).unwrap().status.root_future_margin,
        Some(3)
    );
}

#[test]
fn a_legal_but_suboptimal_stored_action_is_rejected_even_with_the_correct_score() {
    let temp = Temp::new();
    let mut links = [0; 25];
    links[..3].copy_from_slice(&[6, 5, 3]);
    let mut ground = [0; 25];
    ground[0] = 1;
    let root = Graph::new(3, links, ground).unwrap();
    let store = Store::create(temp.file(), root, Normalization::None, open_limits()).unwrap();
    assert_eq!(
        store.run(limits()).unwrap().status.root_future_margin,
        Some(3)
    );
    drop(store);
    let canonical = root.canonicalize(256).key;
    let mut disk = vec![root.edge_count()];
    for word in canonical.words() {
        disk.extend(word.to_be_bytes());
    }
    {
        let db = redb::Database::builder()
            .set_cache_size(1 << 20)
            .open(temp.file())
            .unwrap();
        let transaction = db.begin_write().unwrap();
        {
            let mut states = transaction
                .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                    "r818_graph_states_v1",
                ))
                .unwrap();
            let mut record = states
                .get(disk.as_slice())
                .unwrap()
                .unwrap()
                .value()
                .to_vec();
            assert_eq!(record[1], 3);
            // An interior cut loses all three boxes. Cutting the ground link
            // wins them; leave the true +3 score but replace its recommendation.
            let bad = shark_engine::topology::GraphMove {
                coin: 0,
                other: Some(1),
            };
            canonical.graph().unwrap().play(bad).unwrap();
            record[2..].copy_from_slice(&bad.code().to_le_bytes());
            states.insert(disk.as_slice(), record.as_slice()).unwrap();
        }
        transaction.commit().unwrap();
    }
    let store = Store::open(temp.file(), open_limits()).unwrap();
    assert!(
        store
            .probe(root)
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    store.restart_verification().unwrap();
    assert!(
        store
            .run(limits())
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
}
