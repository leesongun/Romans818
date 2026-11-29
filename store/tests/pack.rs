use shark_engine::{
    BoardSize, Player, Position, SearchLimits, Searcher, checksum,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{
    OpenLimits, PositionStore, Stop, Store, WorkLimits,
    pack::{ExportOptions, Pack, PackOpenLimits},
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
        let p = std::env::temp_dir().join(format!(
            "r818-pack-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("graphs.r818db")
    }
    fn pack(&self) -> PathBuf {
        self.0.join("graphs.r818gp")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn work() -> WorkLimits {
    WorkLimits {
        states: 10000,
        work: 10000,
        transitions: 500000,
        time: None,
        ..WorkLimits::default()
    }
}
fn source(temp: &Temp, policy: Normalization) -> Store {
    let store = Store::create(
        temp.db(),
        Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap(),
        policy,
        OpenLimits {
            cache_bytes: 1 << 20,
            ..OpenLimits::default()
        },
    )
    .unwrap();
    assert_eq!(store.run(work()).unwrap().stopped, Stop::Complete);
    store
}
fn export(store: &Store, temp: &Temp, block: u32) {
    store
        .export_pack(
            temp.pack(),
            ExportOptions {
                block_entries: block,
                max_remaining: None,
                work: work(),
            },
        )
        .unwrap();
}
fn open() -> PackOpenLimits {
    PackOpenLimits {
        cache_bytes: 1 << 14,
        ..PackOpenLimits::default()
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
fn minimax(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let values = p
        .legal_moves()
        .map(|mv| {
            let mut next = p;
            next.play(mv).unwrap();
            minimax(next, memo)
        })
        .collect::<Vec<_>>();
    let value = if p.player() == Player::Zero {
        *values.iter().max().unwrap()
    } else {
        *values.iter().min().unwrap()
    };
    memo.insert(key, value);
    value
}

#[test]
fn front_coded_packs_recover_every_small_value_and_optimal_physical_move() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = HashMap::new();
    for (policy, count) in [
        (Normalization::None, 192),
        (Normalization::CapturePrefixes, 94),
    ] {
        let temp = Temp::new();
        let store = source(&temp, policy);
        for block in [1, 17, 512] {
            export(&store, &temp, block);
            let pack = Pack::open(temp.pack(), open()).unwrap();
            let info = pack.info().unwrap();
            assert_eq!(info.states, count);
            assert_eq!(info.root_future_margin, Some(2));
            assert_eq!(pack.verify(work()).unwrap().states, count);
            for drawn in 0..=size.edge_mask() {
                let p = position(size, drawn);
                let expected = minimax(p, &mut reference);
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
                    let mv = physical_action(p, action).unwrap();
                    let mut next = p;
                    next.play(mv).unwrap();
                    assert_eq!(
                        minimax(next, &mut reference),
                        expected,
                        "{policy:?} block{block}: {mv} at {drawn:x}"
                    );
                }
            }
            assert!(pack.cache_stats().unwrap().cached_payload_bytes <= open().cache_bytes);
            if policy == Normalization::CapturePrefixes && block == 17 {
                let large = BoardSize::FIVE;
                let mut remaining = 0;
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
            assert!(analysis.exact);
            assert_eq!(analysis.value, 2);
            assert_eq!(analysis.reduced_hits, 1);
        }
    }
}

#[test]
fn failed_bounded_exports_preserve_the_existing_file_and_own_their_temporary_files() {
    let temp = Temp::new();
    let store = source(&temp, Normalization::CapturePrefixes);
    export(&store, &temp, 17);
    let original = std::fs::read(temp.pack()).unwrap();
    let prior = Pack::open(temp.pack(), open()).unwrap();
    export(&store, &temp, 17);
    assert_eq!(std::fs::read(temp.pack()).unwrap(), original);
    assert_eq!(prior.info().unwrap().root_future_margin, Some(2));
    for variant in 0..6 {
        let mut options = ExportOptions {
            block_entries: 17,
            max_remaining: None,
            work: work(),
        };
        match variant {
            0 => options.work.work = 1,
            1 => options.work.transitions = 1,
            2 => options.work.time = Some(Duration::ZERO),
            3 => options.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            4 => options.block_entries = 0,
            _ => options.block_entries = 4097,
        }
        assert!(store.export_pack(temp.pack(), options).is_err());
        assert_eq!(std::fs::read(temp.pack()).unwrap(), original);
        assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), 2);
    }
    assert!(
        store
            .export_pack(
                temp.db(),
                ExportOptions {
                    work: work(),
                    ..ExportOptions::default()
                }
            )
            .is_err()
    );
    let pack = Pack::open(temp.pack(), open()).unwrap();
    assert!(pack.verify(WorkLimits { work: 0, ..work() }).is_err());
    assert!(
        pack.verify(WorkLimits {
            transitions: 0,
            ..work()
        })
        .is_err()
    );
    assert!(
        pack.verify(WorkLimits {
            time: Some(Duration::ZERO),
            ..work()
        })
        .is_err()
    );
    assert_eq!(pack.info().unwrap().root_future_margin, Some(2));
    assert!(
        Pack::open(
            temp.pack(),
            PackOpenLimits {
                canonical_branches: 0,
                ..open()
            }
        )
        .is_err()
    );
    assert!(
        Pack::open(
            temp.pack(),
            PackOpenLimits {
                cache_bytes: 1024,
                ..open()
            }
        )
        .is_err()
    );
}

#[test]
fn cold_block_and_index_page_eviction_preserve_full_bellman_verification() {
    let temp = Temp::new();
    let mut ground = [0; 25];
    ground[..12].fill(4);
    let root = Graph::new(12, [0; 25], ground).unwrap();
    let store = Store::create(
        temp.db(),
        root,
        Normalization::None,
        OpenLimits {
            cache_bytes: 1 << 20,
            ..OpenLimits::default()
        },
    )
    .unwrap();
    let solved = store.run(work()).unwrap();
    assert_eq!(solved.stopped, Stop::Complete);
    assert_eq!(solved.status.states, 1820);
    export(&store, &temp, 16);
    let pack = Pack::open(temp.pack(), open()).unwrap();
    let verified = pack.verify(work()).unwrap();
    assert_eq!(verified.states, 1820);
    let stats = pack.cache_stats().unwrap();
    assert!(stats.block_evictions > 0);
    assert!(stats.index_page_evictions > 0);
    assert!(stats.cached_payload_bytes <= open().cache_bytes);
    assert_eq!(
        pack.probe(root).unwrap().unwrap().value,
        store.probe(root).unwrap().unwrap().value
    );
}

#[test]
fn malformed_headers_indexes_and_blocks_never_supply_exact_values() {
    let temp = Temp::new();
    let store = source(&temp, Normalization::CapturePrefixes);
    export(&store, &temp, 17);
    let original = std::fs::read(temp.pack()).unwrap();
    let damaged = temp.0.join("damaged.r818gp");
    let index = u64::from_le_bytes(original[152..160].try_into().unwrap()) as usize;
    for offset in [
        0,
        8,
        16,
        136,
        176,
        184,
        255,
        256,
        index,
        index + 49,
        index + 73,
        original.len() - 1,
    ] {
        let mut bytes = original.clone();
        bytes[offset] ^= 0x80;
        std::fs::write(&damaged, bytes).unwrap();
        if let Ok(pack) = Pack::open(&damaged, open()) {
            assert!(
                pack.verify(work()).is_err(),
                "accepted corruption at {offset}"
            );
        }
    }
    for len in [0, 7, 255, 256, original.len() - 1] {
        std::fs::write(&damaged, &original[..len]).unwrap();
        assert!(Pack::open(&damaged, open()).is_err());
    }
    let mut bytes = original.clone();
    bytes.push(0);
    std::fs::write(&damaged, bytes).unwrap();
    assert!(Pack::open(&damaged, open()).is_err());
}

#[test]
fn valid_header_index_and_block_checksums_do_not_certify_a_false_game_value() {
    let temp = Temp::new();
    let store = source(&temp, Normalization::CapturePrefixes);
    export(&store, &temp, 17);
    let mut bytes = std::fs::read(temp.pack()).unwrap();
    let index = u64::from_le_bytes(bytes[152..160].try_into().unwrap()) as usize;
    let blocks = u64::from_le_bytes(bytes[144..152].try_into().unwrap());
    let ordinal = blocks - 1;
    let base = index + ordinal as usize * 81;
    let offset = u64::from_le_bytes(bytes[base + 49..base + 57].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(bytes[base + 57..base + 61].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(bytes[base + 61..base + 65].try_into().unwrap());
    assert_eq!(bytes[offset + len - 1], 2);
    bytes[offset + len - 1] = 0;
    let identity = checksum::update(0, &bytes[16..136]);
    let seed = checksum::update(identity, &ordinal.to_le_bytes());
    let crc = checksum::update(
        checksum::update(seed, &count.to_le_bytes()),
        &bytes[offset..offset + len],
    );
    bytes[base + 65..base + 73].copy_from_slice(&crc.to_le_bytes());
    let index_crc = checksum::update(seed, &bytes[base..base + 73]);
    bytes[base + 73..base + 81].copy_from_slice(&index_crc.to_le_bytes());
    let false_pack = temp.0.join("false.r818gp");
    std::fs::write(&false_pack, bytes).unwrap();
    let error = Pack::open(false_pack, open()).err().unwrap();
    assert!(error.to_string().contains("Bellman"), "{error}");
}

#[test]
fn separate_processes_can_hold_and_validate_the_same_read_only_pack() {
    const INPUT: &str = "R818_TEST_SHARED_PACK";
    if let Some(input) = std::env::var_os(INPUT) {
        let pack = Pack::open(input, open()).unwrap();
        let ready = PathBuf::from(std::env::var_os("R818_TEST_PACK_READY").unwrap());
        std::fs::write(ready, b"ready").unwrap();
        let go = PathBuf::from(std::env::var_os("R818_TEST_PACK_GO").unwrap());
        let started = std::time::Instant::now();
        while !go.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(pack.verify(work()).unwrap().states, 94);
        return;
    }
    let temp = Temp::new();
    let store = PositionStore::create(
        temp.db(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        OpenLimits {
            cache_bytes: 1 << 20,
            ..OpenLimits::default()
        },
    )
    .unwrap();
    store.run(work()).unwrap();
    store
        .export_pack(
            temp.pack(),
            PositionExportOptions {
                pack: ExportOptions {
                    block_entries: 17,
                    work: work(),
                    ..ExportOptions::default()
                },
                ..PositionExportOptions::default()
            },
        )
        .unwrap();
    let pack = Pack::open(temp.pack(), open()).unwrap();
    let before = std::fs::read(temp.pack()).unwrap();
    let go = temp.0.join("go");
    let ready = [temp.0.join("ready0"), temp.0.join("ready1")];
    let mut children = Vec::new();
    for file in &ready {
        children.push(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "separate_processes_can_hold_and_validate_the_same_read_only_pack",
                    "--nocapture",
                ])
                .env(INPUT, temp.pack())
                .env("R818_TEST_PACK_READY", file)
                .env("R818_TEST_PACK_GO", &go)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let started = std::time::Instant::now();
    while !ready.iter().all(|p| p.exists()) {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::write(go, b"go").unwrap();
    for child in children {
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert_eq!(std::fs::read(temp.pack()).unwrap(), before);
    assert_eq!(pack.info().unwrap().root_future_margin, Some(2));
}

#[test]
fn solved_lower_prefixes_publish_while_the_source_opening_is_still_unsolved() {
    let temp = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let store = Store::create(
        temp.db(),
        Graph::from_drawn(size, 0).unwrap(),
        Normalization::CapturePrefixes,
        OpenLimits {
            cache_bytes: 1 << 20,
            ..OpenLimits::default()
        },
    )
    .unwrap();
    let report = store.run(WorkLimits { work: 95, ..work() }).unwrap();
    assert_eq!(report.status.phase, shark_store::Phase::Solve);
    assert_eq!(report.status.expanded, 94);
    assert_eq!(report.status.solved, 1);
    assert_eq!(report.status.solved_prefix_edges, Some(1));
    assert_eq!(report.status.root_future_margin, None);
    assert!(
        store
            .export_pack(
                temp.pack(),
                ExportOptions {
                    work: work(),
                    ..ExportOptions::default()
                }
            )
            .is_err()
    );
    let options = ExportOptions {
        max_remaining: Some(0),
        work: WorkLimits {
            states: 1,
            work: 1,
            transitions: 0,
            ..work()
        },
        ..ExportOptions::default()
    };
    let exported = store.export_pack(temp.pack(), options).unwrap();
    assert_eq!(exported.states, 1);
    assert!(!exported.source_root_covered);
    let old_pack = Pack::open(temp.pack(), open()).unwrap();
    let before = std::fs::read(temp.pack()).unwrap();
    let info = old_pack.info().unwrap();
    assert_eq!(info.states, 1);
    assert_eq!(info.max_edges, 0);
    assert_eq!(info.root_future_margin, None);
    assert_eq!(
        old_pack
            .verify(WorkLimits {
                states: 1,
                work: 1,
                transitions: 0,
                ..work()
            })
            .unwrap()
            .states,
        1
    );
    assert!(
        store
            .export_pack(
                temp.pack(),
                ExportOptions {
                    max_remaining: Some(2),
                    work: work(),
                    ..ExportOptions::default()
                }
            )
            .is_err()
    );
    assert_eq!(std::fs::read(temp.pack()).unwrap(), before);
    store.run(work()).unwrap();
    store
        .export_pack(
            temp.pack(),
            ExportOptions {
                max_remaining: Some(2),
                work: work(),
                ..ExportOptions::default()
            },
        )
        .unwrap();
    let pack = Pack::open(temp.pack(), open()).unwrap();
    assert_eq!(pack.info().unwrap().states, 3);
    assert_eq!(pack.info().unwrap().max_edges, 2);
    assert_eq!(pack.info().unwrap().root_future_margin, None);
    for drawn in 0..=size.edge_mask() {
        let graph = Graph::from_drawn(size, drawn).unwrap();
        let core = Normalization::CapturePrefixes.apply(graph, 256);
        let found = pack.probe(graph).unwrap();
        if core.key.graph().unwrap().edge_count() <= 2 {
            assert_eq!(
                found.unwrap().value,
                store.probe(graph).unwrap().unwrap().value
            );
        } else {
            assert!(found.is_none());
        }
    }
    // Atomic publication leaves readers of the preceding generation intact.
    assert_eq!(old_pack.info().unwrap().states, 1);
    assert_eq!(
        old_pack
            .probe(Graph::from_drawn(size, size.edge_mask()).unwrap())
            .unwrap()
            .unwrap()
            .value,
        0
    );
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
}
