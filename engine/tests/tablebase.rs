use shark_engine::tablebase::{
    BuildLimits, BuildRequest, BuildStop, Builder, Database, Plan, Reader,
};
use shark_engine::{BoardSize, Player, Position, SearchLimits, Searcher};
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
            "r818-tablebase-{}-{}",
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

fn unlimited() -> BuildLimits {
    BuildLimits {
        states: 10_000,
        chunks: 1000,
        time: None,
        cancel: None,
    }
}
fn position(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut p = Position::new(size);
    for mv in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << mv.index(size).unwrap()) != 0 {
            p.play(mv).unwrap();
        }
    }
    Position::from_parts(size, drawn, [p.completed_boxes(), 0], player).unwrap()
}
fn minimax(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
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
    for mv in p.legal_moves() {
        let mut child = p;
        child.play(mv).unwrap();
        let value = minimax(child, memo);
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
fn full_2x2_disk_table_matches_independent_minimax_for_every_state() {
    let directory = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let db = Database::create(&directory.0, size, 128).unwrap();
    let built = Builder::new(db.clone(), 8192)
        .unwrap()
        .build(BuildRequest::sequential(12), unlimited())
        .unwrap();
    assert_eq!(built.stopped, BuildStop::Complete);
    assert_eq!(built.committed_states, 4096);
    assert_eq!(built.transitions, 12 * 2048);
    let inspection = db.inspect(12, 1000).unwrap();
    assert_eq!(inspection.present_states, 4096);
    assert_eq!(inspection.missing_chunks, 0);
    assert!(!inspection.truncated);
    let mut reader = Reader::new(db.clone(), 8192).unwrap();
    let values = reader.verify_values(12, 5000, 1000).unwrap();
    assert_eq!(values.checked_states, 4096);
    assert_eq!(values.missing_chunks, 0);
    assert!(!values.truncated);
    let mut memo = HashMap::new();
    for drawn in 0..=size.edge_mask() {
        for player in [Player::Zero, Player::One] {
            let p = position(size, drawn, player);
            let probe = reader.probe(drawn).unwrap().unwrap();
            let expected = minimax(p, &mut memo);
            let projected = p.margin()
                + if player == Player::Zero {
                    probe.value
                } else {
                    -probe.value
                };
            assert_eq!(projected, expected, "edges {drawn:x}");
            if let Some(mv) = probe.best_move {
                let mut child = p;
                child.play(mv).unwrap();
                assert_eq!(minimax(child, &mut memo), expected);
            } else {
                assert!(p.is_over());
            }
            assert!(reader.resident_bytes() <= 8192);
        }
    }
    let reader = Reader::new(db, 8192).unwrap();
    let result = Searcher::new(size, 0)
        .unwrap()
        .with_tablebase(reader)
        .unwrap()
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
    assert_eq!(result.nodes, 1);
    assert_eq!(result.tablebase_hits, 1);
}

#[test]
fn checkpoint_resume_and_explicit_worker_partitions_agree() {
    let directory = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let db = Database::create(&directory.0, size, 16).unwrap();
    let mut builder = Builder::new(db.clone(), 256).unwrap();
    let limits = BuildLimits {
        states: 60,
        ..unlimited()
    };
    let first = builder
        .build(BuildRequest::sequential(3), limits.clone())
        .unwrap();
    assert_eq!(first.stopped, BuildStop::StateBudget);
    assert!(first.committed_states > 0 && first.evaluated_states <= 60);
    for _ in 0..10 {
        let report = builder
            .build(BuildRequest::sequential(3), limits.clone())
            .unwrap();
        assert!(report.evaluated_states <= 60);
        if report.stopped == BuildStop::Complete {
            break;
        }
    }
    let report = builder
        .build(BuildRequest::sequential(3), unlimited())
        .unwrap();
    assert_eq!(report.stopped, BuildStop::Complete);
    assert_eq!(report.evaluated_states, 0);
    assert!(report.skipped_chunks > 0);
    for layer in 4..=12 {
        for worker in 0..3 {
            let request = BuildRequest {
                max_remaining: layer,
                layer: Some(layer),
                workers: 3,
                worker,
                start_chunk: 0,
            };
            assert_eq!(
                builder.build(request, unlimited()).unwrap().stopped,
                BuildStop::Complete
            );
        }
    }
    assert_eq!(db.inspect(12, 2000).unwrap().present_states, 4096);
    let verify = Reader::new(db.clone(), 256)
        .unwrap()
        .verify_values(12, 5000, 2000)
        .unwrap();
    assert_eq!(verify.checked_states, 4096);
    assert_eq!(verify.missing_chunks, 0);
    assert!(Database::create(&directory.0, size, 128).is_err());
    assert!(Database::create(&directory.0, BoardSize::FIVE, 16).is_err());
    let bad = BuildRequest {
        start_chunk: u64::MAX,
        layer: Some(12),
        ..BuildRequest::sequential(12)
    };
    assert!(builder.build(bad, unlimited()).is_err());
}

#[test]
fn work_limits_missing_dependencies_and_partial_coverage_are_safe() {
    let directory = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let db = Database::create(&directory.0, size, 16).unwrap();
    let mut builder = Builder::new(db.clone(), 64).unwrap();
    for (limits, reason) in [
        (
            BuildLimits {
                states: 0,
                ..unlimited()
            },
            BuildStop::StateBudget,
        ),
        (
            BuildLimits {
                chunks: 0,
                ..unlimited()
            },
            BuildStop::ChunkBudget,
        ),
        (
            BuildLimits {
                time: Some(Duration::ZERO),
                ..unlimited()
            },
            BuildStop::TimeLimit,
        ),
        (
            BuildLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..unlimited()
            },
            BuildStop::Cancelled,
        ),
    ] {
        let result = builder.build(BuildRequest::sequential(12), limits).unwrap();
        assert_eq!(result.stopped, reason);
        assert_eq!(result.committed_states, 0);
    }
    assert!(
        builder
            .build(
                BuildRequest {
                    layer: Some(2),
                    ..BuildRequest::sequential(2)
                },
                unlimited()
            )
            .is_err()
    );
    assert!(!db.chunk_path(2, 0).exists());
    let mut reader = Reader::new(db.clone(), 64).unwrap();
    assert!(reader.lookup(0).unwrap().is_none());
    assert!(reader.verify_values(12, 1000, 2).unwrap().truncated);
    builder
        .build(BuildRequest::sequential(2), unlimited())
        .unwrap();
    reader.refresh().unwrap();
    assert!(reader.lookup(size.edge_mask() ^ 1).unwrap().is_some());
    assert!(reader.lookup(0).unwrap().is_none());
    assert!(reader.lookup(1 << 12).is_err());
    assert!(reader.resident_bytes() <= 64);
}

#[test]
fn corrupt_and_truncated_chunks_are_rejected_and_never_silently_rebuilt() {
    let directory = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let db = Database::create(&directory.0, size, 16).unwrap();
    Builder::new(db.clone(), 128)
        .unwrap()
        .build(BuildRequest::sequential(2), unlimited())
        .unwrap();
    let path = db.chunk_path(1, 0);
    let original = std::fs::read(&path).unwrap();
    for bytes in [
        {
            let mut b = original.clone();
            b[64] ^= 1;
            b
        },
        original[..original.len() - 1].to_vec(),
        {
            let mut b = original.clone();
            b[16] ^= 1;
            b
        },
    ] {
        std::fs::write(&path, &bytes).unwrap();
        assert!(db.inspect(2, 100).is_err());
        assert!(
            Reader::new(db.clone(), 128)
                .unwrap()
                .lookup(size.edge_mask() ^ 1)
                .is_err()
        );
        assert!(
            Builder::new(db.clone(), 128)
                .unwrap()
                .build(BuildRequest::sequential(2), unlimited())
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    std::fs::write(&path, original).unwrap();
    assert!(db.inspect(2, 100).is_ok());
    std::fs::write(
        directory.0.join("tablebase.r818"),
        "romans818-tablebase 999\n",
    )
    .unwrap();
    assert!(Database::open(&directory.0).is_err());
}

#[test]
fn full_5x5_plan_uses_wide_counts_and_never_starts_a_build() {
    assert!(BuildLimits::default().states >= shark_engine::tablebase::DEFAULT_CHUNK_ENTRIES);
    let plan = Plan::new(BoardSize::FIVE, 60, 1 << 20).unwrap();
    assert_eq!(plan.states, 1 << 60);
    assert_eq!(plan.transitions, 60 * (1u128 << 59));
    assert_eq!(plan.peak_layer_pair_bytes, 232_714_176_627_630_544);
    assert!(plan.bytes > 1u128 << 60);
    assert_eq!(
        Plan::new(BoardSize::new(2).unwrap(), 12, 128)
            .unwrap()
            .states,
        4096
    );
    assert!(Plan::new(BoardSize::FIVE, 61, 128).is_err());
    assert!(Plan::new(BoardSize::FIVE, 3, 100).is_err());
}

#[test]
fn all_5x5_states_with_two_remaining_edges_match_the_full_score_model() {
    let directory = Temp::new();
    let size = BoardSize::FIVE;
    let database = Database::create(&directory.0, size, 256).unwrap();
    let result = Builder::new(database.clone(), 8192)
        .unwrap()
        .build(BuildRequest::sequential(2), unlimited())
        .unwrap();
    assert_eq!(result.committed_states, 1831);
    let mut reader = Reader::new(database, 8192).unwrap();
    let mut reference = HashMap::new();
    for k in 0..=2 {
        for rank in 0..shark_engine::tablebase::index::combinations(60, k) {
            let remaining = shark_engine::tablebase::index::unrank(60, k, rank).unwrap();
            for player in [Player::Zero, Player::One] {
                let p = position(size, size.edge_mask() ^ remaining, player);
                let value = reader.probe(p.drawn()).unwrap().unwrap().value;
                let projected = p.margin()
                    + if player == Player::Zero {
                        value
                    } else {
                        -value
                    };
                assert_eq!(projected, minimax(p, &mut reference));
            }
        }
    }
}

#[test]
fn an_exact_score_without_a_recoverable_optimal_move_is_not_a_search_hit() {
    let directory = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let database = Database::create(&directory.0, size, 128).unwrap();
    Builder::new(database.clone(), 8192)
        .unwrap()
        .build(BuildRequest::sequential(12), unlimited())
        .unwrap();
    std::fs::remove_dir_all(database.chunk_path(11, 0).parent().unwrap()).unwrap();
    let mut reader = Reader::new(database, 8192).unwrap();
    assert_eq!(reader.lookup(0).unwrap(), Some(2));
    assert!(reader.probe(0).unwrap().is_none());
    let result = Searcher::new(size, 0)
        .unwrap()
        .with_tablebase(reader)
        .unwrap()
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
    assert!(!result.exact);
    assert_eq!(result.tablebase_hits, 0);
}

#[test]
fn duplicate_worker_processes_publish_identical_complete_chunks() {
    let directory = Temp::new();
    let size = BoardSize::new(2).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let db = Database::create(&directory.0, size, 128).unwrap();
            Builder::new(db, 8192)
                .unwrap()
                .build(BuildRequest::sequential(12), unlimited())
                .unwrap()
        });
        let second = scope.spawn(|| {
            let db = Database::create(&directory.0, size, 128).unwrap();
            Builder::new(db, 8192)
                .unwrap()
                .build(BuildRequest::sequential(12), unlimited())
                .unwrap()
        });
        assert_eq!(first.join().unwrap().stopped, BuildStop::Complete);
        assert_eq!(second.join().unwrap().stopped, BuildStop::Complete);
    });
    let db = Database::open(&directory.0).unwrap();
    let verification = Reader::new(db, 8192)
        .unwrap()
        .verify_values(12, 5000, 1000)
        .unwrap();
    assert_eq!(verification.checked_states, 4096);
    assert_eq!(verification.missing_chunks, 0);
}
