use shark_engine::{
    BoardSize, Player, Position, SearchLimits, Searcher,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{
    OpenLimits, Phase, PositionStore, Stop, Store, WorkLimits,
    pack::{ExportOptions, Pack, PackOpenLimits, SortLimits},
    positions::PositionExportOptions,
};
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
            "r818-position-pack-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn db(&self) -> PathBuf {
        self.0.join("positions.r818db")
    }
    fn pack(&self) -> PathBuf {
        self.0.join("positions.r818gp")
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
        states: 10_000,
        work: 10_000,
        transitions: 500_000,
        ..WorkLimits::default()
    }
}
fn open() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..OpenLimits::default()
    }
}
fn pack_open() -> PackOpenLimits {
    PackOpenLimits {
        cache_bytes: 1 << 14,
        ..PackOpenLimits::default()
    }
}
fn options() -> PositionExportOptions {
    PositionExportOptions {
        pack: ExportOptions {
            block_entries: 17,
            work: work(),
            ..ExportOptions::default()
        },
        sort: SortLimits {
            buffer_bytes: 50,
            scratch_bytes: 1 << 20,
            merge_fan_in: 2,
        },
    }
}
fn source(temp: &Temp, policy: Normalization) -> PositionStore {
    let store = PositionStore::create_with_hash_bits(
        temp.db(),
        BoardSize::new(2).unwrap(),
        0,
        policy,
        open(),
        0,
    )
    .unwrap();
    assert_eq!(store.run(work()).unwrap().stopped, Stop::Complete);
    store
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
        let v = score(next, memo);
        best = if p.player() == Player::Zero {
            best.max(v)
        } else {
            best.min(v)
        };
    }
    memo.insert(key, best);
    best
}

#[test]
fn externally_sorted_packs_match_reference_bytes_and_independent_values_and_moves() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = HashMap::new();
    for (policy, count) in [
        (Normalization::None, 192),
        (Normalization::CapturePrefixes, 94),
    ] {
        let temp = Temp::new();
        let store = source(&temp, policy);
        let reference = Store::create(
            temp.0.join("reference.r818db"),
            Graph::from_drawn(size, 0).unwrap(),
            policy,
            open(),
        )
        .unwrap();
        reference.run(work()).unwrap();
        let expected_path = temp.0.join("reference.r818gp");
        reference
            .export_pack(&expected_path, options().pack)
            .unwrap();
        let expected_bytes = std::fs::read(&expected_path).unwrap();
        let before = store.status().unwrap();
        for (buffer, fan) in [(50, 2), (150, 3), (4096, 16)] {
            let mut opts = options();
            opts.sort.buffer_bytes = buffer;
            opts.sort.merge_fan_in = fan;
            let exported = store.export_pack(temp.pack(), opts).unwrap();
            assert_eq!(exported.pack.states, count);
            assert!(exported.sort.initial_runs > 1);
            assert!(exported.sort.max_open_runs <= fan);
            assert!(exported.sort.run_buffer_bytes <= buffer);
            assert!(exported.sort.peak_scratch_bytes <= 1 << 20);
            assert_eq!(std::fs::read(temp.pack()).unwrap(), expected_bytes);
        }
        let after = store.status().unwrap();
        assert_eq!(after.phase, Phase::Complete);
        assert_eq!(before.states, after.states);
        assert_eq!(before.transitions, after.transitions);
        let pack = Pack::open(temp.pack(), pack_open()).unwrap();
        assert_eq!(pack.verify(work()).unwrap().states, count);
        for drawn in 0..=size.edge_mask() {
            let p = position(size, drawn);
            let expected = score(p, &mut memo);
            let probe = pack.probe(Graph::from_position(p)).unwrap().unwrap();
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
                let mut next = p;
                next.play(physical_action(p, action).unwrap()).unwrap();
                assert_eq!(score(next, &mut memo), expected);
            }
        }
        let result = Searcher::new(size, 0)
            .unwrap()
            .with_graph_source(Arc::new(pack))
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
fn resource_failures_in_generation_merge_and_encoding_preserve_prior_file_and_checkpoint() {
    let temp = Temp::new();
    let store = source(&temp, Normalization::CapturePrefixes);
    store.export_pack(temp.pack(), options()).unwrap();
    let before = std::fs::read(temp.pack()).unwrap();
    let prior = Pack::open(temp.pack(), pack_open()).unwrap();
    let owned_elsewhere = temp.0.join(".pack-pending-foreign");
    std::fs::create_dir(&owned_elsewhere).unwrap();
    std::fs::write(owned_elsewhere.join("keep"), b"keep").unwrap();
    let entries = std::fs::read_dir(&temp.0).unwrap().count();
    let checkpoint = store.status().unwrap();
    for variant in 0..15 {
        let mut opts = options();
        match variant {
            0 => opts.pack.work.states = 1,
            1 => opts.pack.work.work = 1,
            2 => opts.pack.work.transitions = 0,
            3 => opts.pack.work.time = Some(Duration::ZERO),
            4 => opts.pack.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            5 => opts.sort.buffer_bytes = 49,
            6 => opts.sort.merge_fan_in = 1,
            7 => opts.sort.merge_fan_in = 65,
            8 => opts.sort.scratch_bytes = 0,
            9 => opts.sort.scratch_bytes = 32,
            // Online generation fits; completing the final merge does not.
            10 => opts.sort.scratch_bytes = 94 * 82,
            // One sorted run fits; allocating the pack header does not.
            11 => {
                opts.sort.buffer_bytes = 10_000;
                opts.sort.scratch_bytes = 32 + 50 * 94;
            }
            12 => opts.pack.block_entries = 0,
            13 => opts.pack.block_entries = 4097,
            _ => opts.pack.max_remaining = Some(101),
        }
        assert!(
            store.export_pack(temp.pack(), opts).is_err(),
            "accepted variant {variant}"
        );
        assert_eq!(std::fs::read(temp.pack()).unwrap(), before);
        assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), entries);
        let after = store.status().unwrap();
        assert_eq!(after.transitions, checkpoint.transitions);
        assert_eq!(after.verified, checkpoint.verified);
    }
    assert!(store.export_pack(temp.db(), options()).is_err());
    assert_eq!(prior.info().unwrap().root_future_margin, Some(2));
    assert_eq!(
        std::fs::read(owned_elsewhere.join("keep")).unwrap(),
        b"keep"
    );
}

#[test]
fn solved_lower_prefixes_publish_from_unfinished_position_stores_without_false_root_proofs() {
    let temp = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let store = PositionStore::create_with_hash_bits(
        temp.db(),
        size,
        0,
        Normalization::CapturePrefixes,
        open(),
        0,
    )
    .unwrap();
    assert!(
        store
            .export_pack(
                temp.pack(),
                PositionExportOptions {
                    pack: ExportOptions {
                        max_remaining: Some(0),
                        ..options().pack
                    },
                    ..options()
                }
            )
            .is_err()
    );
    let report = store.run(WorkLimits { work: 95, ..work() }).unwrap();
    assert_eq!(report.status.phase, Phase::Solve);
    assert_eq!(report.status.solved, 1);
    assert!(store.export_pack(temp.pack(), options()).is_err());
    let mut opts = options();
    opts.pack.max_remaining = Some(0);
    opts.pack.work = WorkLimits {
        states: 1,
        work: 1,
        transitions: 0,
        ..work()
    };
    let exported = store.export_pack(temp.pack(), opts).unwrap();
    assert_eq!(exported.pack.states, 1);
    assert!(!exported.pack.source_root_covered);
    let old = Pack::open(temp.pack(), pack_open()).unwrap();
    assert_eq!(old.info().unwrap().root_future_margin, None);
    assert_eq!(
        old.verify(WorkLimits {
            states: 1,
            work: 1,
            transitions: 0,
            ..work()
        })
        .unwrap()
        .states,
        1
    );
    let before = std::fs::read(temp.pack()).unwrap();
    let mut opts = options();
    opts.pack.max_remaining = Some(2);
    assert!(store.export_pack(temp.pack(), opts.clone()).is_err());
    assert_eq!(std::fs::read(temp.pack()).unwrap(), before);
    store.run(work()).unwrap();
    assert_eq!(store.export_pack(temp.pack(), opts).unwrap().pack.states, 3);
    let pack = Pack::open(temp.pack(), pack_open()).unwrap();
    assert_eq!(pack.info().unwrap().root_future_margin, None);
    pack.verify(work()).unwrap();
    for drawn in 0..=size.edge_mask() {
        let graph = Graph::from_drawn(size, drawn).unwrap();
        let core = Normalization::CapturePrefixes.apply(graph, 256);
        if core.key.graph().unwrap().edge_count() <= 2 {
            assert_eq!(
                pack.probe(graph).unwrap().unwrap().value,
                store.probe(graph).unwrap().unwrap().value
            );
        } else {
            assert!(pack.probe(graph).unwrap().is_none());
        }
    }
    let analysis = Searcher::new(size, 0)
        .unwrap()
        .with_graph_source(Arc::new(pack))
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
    assert!(!analysis.exact);
    assert_eq!(analysis.reduced_hits, 0);
    assert_eq!(old.info().unwrap().states, 1);
}

#[test]
fn a_semantically_false_source_is_not_exported_even_with_valid_database_checksums() {
    use redb::ReadableMultimapTable;
    let temp = Temp::new();
    let store = source(&temp, Normalization::CapturePrefixes);
    store.export_pack(temp.pack(), options()).unwrap();
    let before = std::fs::read(temp.pack()).unwrap();
    drop(store);
    {
        let db = redb::Database::open(temp.db()).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut table = tx
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                    "r818_position_states_v1",
                ))
                .unwrap();
            let (key, value) = {
                let (key, mut rows) = table.iter().unwrap().next_back().unwrap().unwrap();
                (
                    key.value().to_vec(),
                    rows.next().unwrap().unwrap().value().to_vec(),
                )
            };
            let mut bad = value.clone();
            *bad.last_mut().unwrap() = 0;
            table.remove(key.as_slice(), value.as_slice()).unwrap();
            table.insert(key.as_slice(), bad.as_slice()).unwrap();
        }
        tx.commit().unwrap();
    }
    let store = PositionStore::open(temp.db(), open()).unwrap();
    assert!(
        store
            .export_pack(temp.pack(), options())
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    assert_eq!(std::fs::read(temp.pack()).unwrap(), before);
    assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), 2);
}

#[test]
fn a_forced_full_board_capture_prefix_keeps_its_score_offset_in_the_published_pack() {
    let temp = Temp::new();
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
    let p = position(size, size.edge_mask() ^ remaining);
    let store = PositionStore::create(
        temp.db(),
        size,
        p.drawn(),
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    assert_eq!(
        store.run(work()).unwrap().status.root_future_margin,
        Some(25)
    );
    let exported = store.export_pack(temp.pack(), options()).unwrap();
    assert_eq!(exported.pack.states, 1);
    let pack = Pack::open(temp.pack(), pack_open()).unwrap();
    pack.verify(work()).unwrap();
    let probe = pack.probe(Graph::from_position(p)).unwrap().unwrap();
    assert_eq!(probe.value, 25);
    assert_eq!(probe.prefix_captures, 25);
    assert!(
        p.preview(physical_action(p, probe.best.unwrap()).unwrap())
            .unwrap()
            .captures()
            > 0
    );
}
