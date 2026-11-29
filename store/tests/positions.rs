use redb::{ReadableMultimapTable, ReadableTableMetadata};
use shark_engine::{
    BoardSize, Player, Position, SearchLimits, Searcher,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{OpenLimits, Phase, PositionStore, Stop, WorkLimits};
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
            "r818-positions-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn file(&self) -> PathBuf {
        self.0.join("positions.r818db")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn open() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..OpenLimits::default()
    }
}
fn limits() -> WorkLimits {
    WorkLimits {
        time: None,
        states: 10_000,
        work: 10_000,
        transitions: 1_000_000,
        batch_states: 17,
        cancel: None,
    }
}
fn position(size: BoardSize, drawn: u64) -> Position {
    let mut p = Position::new(size);
    for edge in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << edge.index(size).unwrap()) != 0 {
            p.play(edge).unwrap();
        }
    }
    p
}
fn score(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let mut best = if p.player() == Player::Zero {
        i16::MIN
    } else {
        i16::MAX
    };
    for edge in p.legal_moves() {
        let mut next = p;
        next.play(edge).unwrap();
        let value = score(next, memo);
        best = if p.player() == Player::Zero {
            best.max(value)
        } else {
            best.min(value)
        };
    }
    memo.insert(key, best);
    best
}

#[test]
fn exact_values_and_recovered_actions_survive_deliberately_colliding_hashes() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = HashMap::new();
    for (policy, bits, count) in [
        (Normalization::None, 64, 192),
        (Normalization::CapturePrefixes, 64, 94),
        (Normalization::CapturePrefixes, 0, 94),
    ] {
        let temp = Temp::new();
        let store =
            PositionStore::create_with_hash_bits(temp.file(), size, 0, policy, open(), bits)
                .unwrap();
        let report = store.run(limits()).unwrap();
        assert_eq!(report.stopped, Stop::Complete);
        assert_eq!(report.status.states, count);
        assert_eq!(report.status.root_future_margin, Some(2));
        for drawn in 0..=size.edge_mask() {
            let p = position(size, drawn);
            let expected = score(p, &mut memo);
            let probe = store.probe(Graph::from_position(p)).unwrap().unwrap();
            let projected = p.margin()
                + if p.player() == Player::Zero {
                    probe.value
                } else {
                    -probe.value
                };
            assert_eq!(projected, expected, "{policy:?}/{bits} at {drawn:x}");
            if let Some(action) = probe.best {
                let mut next = p;
                next.play(physical_action(p, action).unwrap()).unwrap();
                assert_eq!(score(next, &mut memo), expected);
            }
        }
        // Same edge layer/hash, different graph: it must remain a miss.
        let mut ground = [0; 25];
        ground[..3].fill(4);
        assert!(
            store
                .probe(Graph::new(3, [0; 25], ground).unwrap())
                .unwrap()
                .is_none()
        );
        let result = Searcher::new(size, 0)
            .unwrap()
            .with_graph_source(Arc::new(store))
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
fn collision_cursors_resume_inside_buckets_across_every_phase_and_budget() {
    let temp = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let mut store = PositionStore::create_with_hash_bits(
        temp.file(),
        size,
        0,
        Normalization::CapturePrefixes,
        open(),
        0,
    )
    .unwrap();
    for (work, stop) in [
        (
            WorkLimits {
                states: 1,
                ..limits()
            },
            Stop::StateBudget,
        ),
        (
            WorkLimits {
                work: 0,
                ..limits()
            },
            Stop::WorkBudget,
        ),
        (
            WorkLimits {
                transitions: 1,
                ..limits()
            },
            Stop::TransitionBudget,
        ),
        (
            WorkLimits {
                time: Some(Duration::ZERO),
                ..limits()
            },
            Stop::TimeLimit,
        ),
        (
            WorkLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..limits()
            },
            Stop::Cancelled,
        ),
    ] {
        let report = store.run(work).unwrap();
        assert_eq!(report.stopped, stop);
        assert_eq!(report.status.states, 1);
        assert_eq!(report.committed_work, 0);
    }
    let first = store
        .run(WorkLimits {
            work: 7,
            ..limits()
        })
        .unwrap();
    store.raise_labeling_limit(512).unwrap();
    assert!(store.raise_labeling_limit(256).is_err());
    assert_eq!(store.status().unwrap().states, first.status.states);
    drop(store);
    assert!(PositionStore::open(temp.file(), open()).is_err());
    let raised = OpenLimits {
        canonical_branches: 512,
        ..open()
    };
    let mut phases = Vec::new();
    let mut total = first.committed_work;
    for _ in 0..40 {
        let store = PositionStore::open(temp.file(), raised).unwrap();
        let report = store
            .run(WorkLimits {
                work: 11,
                batch_states: 5,
                ..limits()
            })
            .unwrap();
        total += report.committed_work;
        if !phases.contains(&report.status.phase) {
            phases.push(report.status.phase);
        }
        if report.stopped == Stop::Complete {
            break;
        }
        assert_eq!(report.stopped, Stop::WorkBudget);
        assert!(store.probe(store.root_graph()).is_err());
    }
    assert_eq!(total, 94 * 3);
    assert_eq!(
        phases,
        [Phase::Census, Phase::Solve, Phase::Verify, Phase::Complete]
    );
    let store = PositionStore::open(temp.file(), raised).unwrap();
    store.restart_verification().unwrap();
    assert_eq!(store.status().unwrap().phase, Phase::Verify);
    assert_eq!(store.run(limits()).unwrap().committed_work, 94);
    assert_eq!(store.status().unwrap().root_future_margin, Some(2));
}

#[test]
fn wrong_score_with_valid_database_checksums_is_rejected_by_probe_and_verification() {
    let temp = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let store = PositionStore::create(temp.file(), size, 0, Normalization::CapturePrefixes, open())
        .unwrap();
    store.run(limits()).unwrap();
    drop(store);
    {
        let db = redb::Database::open(temp.file()).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut states = tx
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                    "r818_position_states_v1",
                ))
                .unwrap();
            let (key, value) = {
                let (key, mut rows) = states.iter().unwrap().next_back().unwrap().unwrap();
                (
                    key.value().to_vec(),
                    rows.next().unwrap().unwrap().value().to_vec(),
                )
            };
            let mut bad = value.clone();
            *bad.last_mut().unwrap() = 0;
            states.remove(key.as_slice(), value.as_slice()).unwrap();
            states.insert(key.as_slice(), bad.as_slice()).unwrap();
            assert_eq!(states.len().unwrap(), 94);
        }
        tx.commit().unwrap();
    }
    let store = PositionStore::open(temp.file(), open()).unwrap();
    assert!(
        store
            .probe(store.root_graph())
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    assert!(store.status().unwrap_err().to_string().contains("Bellman"));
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
fn forced_five_board_tail_retains_prefix_score_and_can_probe_other_embeddings() {
    let temp = Temp::new();
    let size = BoardSize::FIVE;
    let mut remaining = 0u64;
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
    let store = PositionStore::create(
        temp.file(),
        size,
        drawn,
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    let result = store.run(limits()).unwrap();
    assert_eq!(result.status.states, 1);
    assert_eq!(result.status.root_future_margin, Some(25));
    assert_eq!(result.transitions, 0);
    let p = position(size, drawn);
    let probe = store.probe(Graph::from_position(p)).unwrap().unwrap();
    assert_eq!(probe.prefix_captures, 25);
    assert!(
        p.preview(physical_action(p, probe.best.unwrap()).unwrap())
            .unwrap()
            .captures()
            > 0
    );
    assert_eq!(
        store
            .probe(Graph::from_drawn(BoardSize::new(1).unwrap(), 15).unwrap())
            .unwrap()
            .unwrap()
            .value,
        0
    );
}

#[test]
fn committed_multimap_checkpoints_survive_process_exit_and_uncommitted_rows_do_not() {
    const VARIABLE: &str = "R818_TEST_POSITION_CRASH_PATH";
    if let Some(path) = std::env::var_os(VARIABLE) {
        let store = PositionStore::create_with_hash_bits(
            &path,
            BoardSize::new(2).unwrap(),
            0,
            Normalization::CapturePrefixes,
            open(),
            1,
        )
        .unwrap();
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
        let tx = db.begin_write().unwrap();
        let mut states = tx
            .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                "r818_position_states_v1",
            ))
            .unwrap();
        states
            .insert([255; 9].as_slice(), [255].as_slice())
            .unwrap();
        std::process::exit(0);
    }
    let temp = Temp::new();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "committed_multimap_checkpoints_survive_process_exit_and_uncommitted_rows_do_not",
            "--nocapture",
        ])
        .env(VARIABLE, temp.file())
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let store = PositionStore::open(temp.file(), open()).unwrap();
    assert_eq!(store.status().unwrap().expanded, 1);
    let report = store.run(limits()).unwrap();
    assert_eq!(report.status.states, 94);
    assert_eq!(report.status.root_future_margin, Some(2));
}

#[test]
fn interrupted_initialization_retries_and_explicit_identities_cannot_be_replaced() {
    let temp = Temp::new();
    let size = BoardSize::new(2).unwrap();
    {
        let db = redb::Database::builder()
            .create_with_file_format_v3(true)
            .create(temp.file())
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
            "r818_position_states_v1",
        ))
        .unwrap();
        tx.abort().unwrap();
    }
    let store = PositionStore::create(temp.file(), size, 0, Normalization::CapturePrefixes, open())
        .unwrap();
    assert_eq!(
        store.run(limits()).unwrap().status.root_future_margin,
        Some(2)
    );
    drop(store);
    assert!(
        PositionStore::create(temp.file(), size, 1, Normalization::CapturePrefixes, open())
            .is_err()
    );
    assert!(PositionStore::create(temp.file(), size, 0, Normalization::None, open()).is_err());
    assert!(
        PositionStore::create_with_hash_bits(
            temp.file(),
            size,
            0,
            Normalization::CapturePrefixes,
            open(),
            1
        )
        .is_err()
    );
    assert!(shark_store::Store::open(temp.file(), open()).is_err());
    assert_eq!(
        PositionStore::open(temp.file(), open())
            .unwrap()
            .status()
            .unwrap()
            .states,
        94
    );
    let invalid = temp.0.join("outside.r818db");
    assert!(PositionStore::create(&invalid, size, 1 << 12, Normalization::None, open()).is_err());
    assert!(!invalid.exists());
}

#[test]
fn incomplete_labeling_discards_the_whole_parent_and_can_resume_with_more_work() {
    let size = BoardSize::new(2).unwrap();
    let (drawn, allowance) = (0..=size.edge_mask())
        .find_map(|drawn| {
            let graph = Graph::from_drawn(size, drawn).unwrap();
            let parent = graph.canonicalize(256);
            (1..=8)
                .find(|&cap| {
                    parent.branches <= cap
                        && graph
                            .moves()
                            .into_iter()
                            .any(|action| !graph.play(action).unwrap().0.canonicalize(cap).complete)
                })
                .map(|cap| (drawn, cap))
        })
        .expect("physical anchored cycle with a more symmetric child");
    let temp = Temp::new();
    let mut store = PositionStore::create(
        temp.file(),
        size,
        drawn,
        Normalization::None,
        OpenLimits {
            canonical_branches: allowance,
            ..open()
        },
    )
    .unwrap();
    let stopped = store.run(limits()).unwrap();
    assert_eq!(stopped.stopped, Stop::LabelingBudget);
    assert_eq!(stopped.committed_work, 0);
    assert_eq!(stopped.status.states, 1);
    store.raise_labeling_limit(256).unwrap();
    let report = store.run(limits()).unwrap();
    let p = position(size, drawn);
    let expected = score(p, &mut HashMap::new());
    let projected = p.margin()
        + if p.player() == Player::Zero {
            report.status.root_future_margin.unwrap()
        } else {
            -report.status.root_future_margin.unwrap()
        };
    assert_eq!(projected, expected);
}

#[test]
fn duplicate_isomorphic_representatives_are_detected_even_if_all_counts_are_adjusted() {
    use redb::ReadableTable;
    use shark_engine::tablebase::index;
    let temp = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let store = PositionStore::create_with_hash_bits(
        temp.file(),
        size,
        0,
        Normalization::CapturePrefixes,
        open(),
        0,
    )
    .unwrap();
    store.run(limits()).unwrap();
    drop(store);
    {
        let db = redb::Database::open(temp.file()).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut states = tx
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                    "r818_position_states_v1",
                ))
                .unwrap();
            let mut bucket = [0; 9];
            bucket[0] = 11;
            let target = Graph::from_drawn(size, 1).unwrap().canonicalize(256).key;
            let encoded = states
                .get(bucket.as_slice())
                .unwrap()
                .find_map(|row| {
                    let row = row.unwrap();
                    let bytes = row.value();
                    let remaining = index::unrank(12, 11, u64::from(bytes[0])).unwrap();
                    (Graph::from_drawn(size, size.edge_mask() ^ remaining)
                        .unwrap()
                        .canonicalize(256)
                        .key
                        == target)
                        .then(|| bytes.to_vec())
                })
                .unwrap();
            assert_eq!(encoded.len(), 2);
            let existing = index::unrank(12, 11, u64::from(encoded[0])).unwrap();
            let drawn = if existing == size.edge_mask() ^ 1 {
                2
            } else {
                1
            };
            let key = Graph::from_drawn(size, drawn)
                .unwrap()
                .canonicalize(256)
                .key;
            assert_eq!(
                key,
                Graph::from_drawn(size, size.edge_mask() ^ existing)
                    .unwrap()
                    .canonicalize(256)
                    .key
            );
            let duplicate = [
                index::rank(size.edge_mask() ^ drawn, 12).unwrap() as u8,
                encoded[1],
            ];
            assert!(
                !states
                    .insert(bucket.as_slice(), duplicate.as_slice())
                    .unwrap()
            );
            let mut metadata = tx
                .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                    "r818_position_meta_v1",
                ))
                .unwrap();
            let mut progress = metadata.get(1).unwrap().unwrap().value().to_vec();
            for start in [1, 9, 17, 25] {
                let count = u64::from_le_bytes(progress[start..start + 8].try_into().unwrap()) + 1;
                progress[start..start + 8].copy_from_slice(&count.to_le_bytes());
            }
            metadata.insert(1, progress.as_slice()).unwrap();
        }
        tx.commit().unwrap();
    }
    let store = PositionStore::open(temp.file(), open()).unwrap();
    assert!(
        store
            .probe(store.root_graph())
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
    store.restart_verification().unwrap();
    assert!(
        store
            .run(limits())
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
}

#[test]
fn sampled_five_board_tails_match_independent_full_score_minimax() {
    let size = BoardSize::FIVE;
    let mut random = 818u64;
    let mut reference = HashMap::new();
    for ordinal in 0..12 {
        let mut remaining = 0u64;
        while remaining.count_ones() < 7 + ordinal % 3 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            remaining |= 1 << (random % 60);
        }
        let drawn = size.edge_mask() ^ remaining;
        let p = position(size, drawn);
        let expected = score(p, &mut reference);
        for policy in [Normalization::None, Normalization::CapturePrefixes] {
            let temp = Temp::new();
            let store =
                PositionStore::create_with_hash_bits(temp.file(), size, drawn, policy, open(), 1)
                    .unwrap();
            let report = store.run(limits()).unwrap();
            assert_eq!(report.stopped, Stop::Complete);
            let probe = store.probe(Graph::from_position(p)).unwrap().unwrap();
            let projected = p.margin()
                + if p.player() == Player::Zero {
                    probe.value
                } else {
                    -probe.value
                };
            assert_eq!(projected, expected, "{policy:?} at {drawn:x}");
            let mut next = p;
            next.play(physical_action(p, probe.best.unwrap()).unwrap())
                .unwrap();
            assert_eq!(score(next, &mut reference), expected);
        }
    }
}
