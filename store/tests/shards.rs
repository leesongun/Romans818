use shark_engine::{
    BoardSize, Player, Position, SearchLimits, Searcher, checksum,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{
    OpenLimits, Phase, PositionStore, Stop, WorkLimits,
    pack::{
        ExportOptions, Pack, PackOpenLimits, SortLimits,
        sharded::{ShardExportOptions, ShardOpenLimits, ShardedPack},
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
            "r818-shards-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("source.r818db")
    }
    fn out(&self) -> PathBuf {
        self.0.join("table.r818gs")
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
        states: 10000,
        work: 10000,
        transitions: 500000,
        ..WorkLimits::default()
    }
}
fn open() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..OpenLimits::default()
    }
}
fn read() -> ShardOpenLimits {
    ShardOpenLimits {
        cache_bytes: 1 << 20,
        open_parts: 2,
        ..ShardOpenLimits::default()
    }
}
fn options() -> ShardExportOptions {
    ShardExportOptions {
        pack: ExportOptions {
            block_entries: 2,
            work: work(),
            ..ExportOptions::default()
        },
        sort: SortLimits {
            buffer_bytes: 50,
            scratch_bytes: 1 << 20,
            merge_fan_in: 2,
        },
        partition_bits: 1,
        artifact_bytes: 1 << 20,
        max_part_states: 10000,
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
    assert_eq!(s.run(work()).unwrap().stopped, Stop::Complete);
    s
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
fn score(p: Position, m: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let k = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = m.get(&k) {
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
        let v = score(c, m);
        best = if p.player() == Player::Zero {
            best.max(v)
        } else {
            best.min(v)
        };
    }
    m.insert(k, best);
    best
}
fn part_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in std::fs::read_dir(root).unwrap() {
        let dir = dir.unwrap().path();
        if dir.is_dir() {
            for file in std::fs::read_dir(dir).unwrap() {
                let file = file.unwrap().path();
                if file.extension().is_some_and(|v| v == "r818part") {
                    files.push(file);
                }
            }
        }
    }
    files.sort();
    files
}

#[test]
fn parts_recover_small_game_values_and_actions_across_hash_and_layer_boundaries() {
    let size = BoardSize::new(2).unwrap();
    let mut reference = HashMap::new();
    for (policy, hash, bits, count) in [
        (Normalization::None, 64, 1, 192),
        (Normalization::CapturePrefixes, 64, 2, 94),
        (Normalization::CapturePrefixes, 0, 0, 94),
        (Normalization::CapturePrefixes, 1, 1, 94),
    ] {
        let t = Temp::new();
        let s = source(&t, policy, hash);
        let mut opts = options();
        opts.partition_bits = bits;
        let exported = s.export_shards(t.out(), opts).unwrap();
        assert_eq!(exported.states, count);
        assert!(exported.parts > 1);
        assert!(exported.max_part_states < exported.states);
        assert!(exported.peak_scratch_bytes <= 1 << 20);
        let pack = ShardedPack::open(t.out(), read()).unwrap();
        assert_eq!(pack.info().unwrap().root_future_margin, Some(2));
        let verified = pack.verify(work()).unwrap();
        assert_eq!(verified.states, count);
        assert_eq!(verified.transitions, exported.transitions);
        for drawn in 0..=size.edge_mask() {
            if hash < 64 && drawn % 17 != 0 {
                continue;
            }
            let p = position(size, drawn);
            let expected = score(p, &mut reference);
            let probe = pack.probe(Graph::from_position(p)).unwrap().unwrap();
            assert_eq!(
                p.margin()
                    + if p.player() == Player::Zero {
                        probe.value
                    } else {
                        -probe.value
                    },
                expected,
                "{policy:?}/{hash}/{bits} at {drawn:x}"
            );
            if let Some(action) = probe.best {
                let mut c = p;
                c.play(physical_action(p, action).unwrap()).unwrap();
                assert_eq!(score(c, &mut reference), expected);
            }
        }
        let stats = pack.cache_stats().unwrap();
        assert!(stats.open_parts <= 2);
        assert!(stats.cached_parts <= 256);
        assert!(stats.cached_payload_bytes <= 1 << 20);
        assert!(stats.part_evictions > 0);
        assert!(stats.part_cache_hits > 0);
        let directory = pack.generation_directory().unwrap();
        for path in part_files(&directory) {
            assert!(
                Pack::open(
                    path,
                    PackOpenLimits {
                        cache_bytes: 1 << 20,
                        ..PackOpenLimits::default()
                    }
                )
                .is_err()
            );
        }
        let a = Searcher::new(size, 0)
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
        assert!(a.exact);
        assert_eq!(a.value, 2);
        assert_eq!(a.reduced_hits, 1);
    }
}

fn all_parts(t: &Temp) -> HashMap<PathBuf, Vec<u8>> {
    let mut found = HashMap::new();
    for entry in std::fs::read_dir(&t.0).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir()
            && p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".r818-shards-")
        {
            for f in part_files(&p) {
                found.insert(f.clone(), std::fs::read(f).unwrap());
            }
        }
    }
    found
}

#[test]
fn incremental_catalogs_reuse_parts_upgrade_v1_and_preserve_every_small_value_and_action() {
    let mut reference = HashMap::new();
    let size = BoardSize::new(2).unwrap();
    for (policy, hash, bits, count) in [
        (Normalization::None, 64, 1, 192),
        (Normalization::CapturePrefixes, 0, 0, 94),
        (Normalization::CapturePrefixes, 64, 2, 94),
    ] {
        let t = Temp::new();
        let s = source(&t, policy, hash);
        let mut o = options();
        o.partition_bits = bits;
        o.pack.max_remaining = Some(0);
        let first = s.export_shards(t.out(), o.clone()).unwrap();
        assert_eq!(first.catalog_version, 1);
        assert_eq!(first.new_states, 1);
        assert_eq!(first.reused_states, 0);
        let original = all_parts(&t);
        let old = ShardedPack::open(t.out(), read()).unwrap();
        o.pack.max_remaining = Some(2);
        let second = s.extend_shards(t.out(), o.clone()).unwrap();
        assert_eq!(second.catalog_version, 2);
        assert!(second.new_states > 0);
        assert_eq!(second.reused_states, 1);
        assert_eq!(second.states, second.new_states + second.reused_states);
        assert_eq!(
            second.file_bytes,
            second.new_file_bytes + second.reused_file_bytes
        );
        for (p, bytes) in &original {
            assert_eq!(&std::fs::read(p).unwrap(), bytes);
        }
        assert_eq!(old.verify(work()).unwrap().states, 1);
        let middle = ShardedPack::open(t.out(), read()).unwrap();
        let middle_count = middle.info().unwrap().states;
        let existing = all_parts(&t);
        o.pack.max_remaining = None;
        let final_report = s.extend_shards(t.out(), o.clone()).unwrap();
        assert_eq!(final_report.states, count);
        assert_eq!(final_report.reused_states, middle_count);
        assert_eq!(final_report.new_states, count - middle_count);
        for (p, bytes) in &existing {
            assert_eq!(&std::fs::read(p).unwrap(), bytes);
        }
        assert_eq!(all_parts(&t).len() as u64, final_report.parts);
        assert_eq!(old.verify(work()).unwrap().states, 1);
        assert_eq!(middle.verify(work()).unwrap().states, middle_count);
        let full = ShardedPack::open(t.out(), read()).unwrap();
        assert_eq!(full.info().unwrap().catalog_version, 2);
        assert_eq!(full.verify(work()).unwrap().states, count);
        for drawn in 0..=size.edge_mask() {
            let p = position(size, drawn);
            let expected = score(p, &mut reference);
            let probe = full.probe(Graph::from_position(p)).unwrap().unwrap();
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
                assert_eq!(score(child, &mut reference), expected);
            }
        }
        let catalog = std::fs::read(t.out()).unwrap();
        let files = all_parts(&t);
        o.pack.work.work = 0;
        o.pack.work.states = 0;
        o.pack.work.transitions = 0;
        o.artifact_bytes = 1;
        let noop = s.extend_shards(t.out(), o).unwrap();
        assert_eq!(noop.new_states, 0);
        assert_eq!(noop.new_file_bytes, 0);
        assert_eq!(noop.reused_states, count);
        assert_eq!(noop.reused_file_bytes, noop.file_bytes);
        assert_eq!(std::fs::read(t.out()).unwrap(), catalog);
        assert_eq!(all_parts(&t), files);
        // A full replacement remains v1, and the shared-generation reader still works.
        let mut replacement = options();
        replacement.partition_bits = bits;
        assert_eq!(
            s.export_shards(t.out(), replacement)
                .unwrap()
                .catalog_version,
            1
        );
        assert_eq!(full.verify(work()).unwrap().states, count);
    }
}

#[test]
fn incremental_failures_leave_base_bytes_and_files_intact_and_charge_only_new_records() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let mut o = options();
    o.pack.max_remaining = Some(2);
    let base = s.export_shards(t.out(), o.clone()).unwrap();
    let original = std::fs::read(t.out()).unwrap();
    let files = all_parts(&t);
    let entries = std::fs::read_dir(&t.0).unwrap().count();
    let new_states = 94 - base.states;
    o.pack.max_remaining = None;
    for variant in 0..11 {
        let mut bad = o.clone();
        match variant {
            0 => bad.pack.work.states = 0,
            1 => bad.pack.work.work = 0,
            2 => bad.pack.work.transitions = 0,
            3 => bad.pack.work.time = Some(Duration::ZERO),
            4 => bad.pack.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            5 => bad.artifact_bytes = 1,
            6 => bad.sort.scratch_bytes = 1,
            7 => bad.max_part_states = 1,
            8 => bad.pack.work.work = new_states,
            9 => bad.pack.block_entries = 3,
            10 => bad.partition_bits = 2,
            _ => unreachable!(),
        }
        assert!(
            s.extend_shards(t.out(), bad).is_err(),
            "accepted variant {variant}"
        );
        assert_eq!(std::fs::read(t.out()).unwrap(), original);
        assert_eq!(all_parts(&t), files);
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), entries);
    }
    let mut shrink = o.clone();
    shrink.pack.max_remaining = Some(1);
    assert!(s.extend_shards(t.out(), shrink).is_err());
    o.pack.work.states = new_states;
    o.pack.work.work = 2 * new_states;
    let r = s.extend_shards(t.out(), o).unwrap();
    assert_eq!(r.new_states, new_states);
    assert_eq!(r.states, 94);
    ShardedPack::open(t.out(), read())
        .unwrap()
        .verify(work())
        .unwrap();
}

#[test]
fn metadata_only_extension_and_small_new_artifact_budget_do_not_copy_the_base() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let mut o = options();
    o.pack.max_remaining = Some(0);
    s.extend_shards(t.out(), o.clone()).unwrap();
    let files = all_parts(&t);
    o.pack.max_remaining = Some(1);
    o.pack.work.work = 0;
    o.pack.work.states = 0;
    let r = s.extend_shards(t.out(), o.clone()).unwrap();
    assert_eq!(r.states, 1);
    assert_eq!(r.new_states, 0);
    assert_eq!(r.new_parts, 0);
    assert!(r.new_file_bytes > 0);
    assert_eq!(all_parts(&t), files);
    assert_eq!(
        ShardedPack::open(t.out(), read())
            .unwrap()
            .verify(work())
            .unwrap()
            .states,
        1
    );
    o.pack.work = work();
    o.pack.max_remaining = Some(11);
    s.extend_shards(t.out(), o.clone()).unwrap();
    let catalog_bytes = 256 + 13 * 2 * 64; // Root has twelve edges and B=1.
    o.pack.max_remaining = None;
    o.artifact_bytes = catalog_bytes + 256 + 51 + 81;
    o.pack.work.states = 1;
    o.pack.work.work = 2;
    let r = s.extend_shards(t.out(), o.clone()).unwrap();
    assert_eq!(r.new_states, 1);
    assert!(r.file_bytes > o.artifact_bytes);
    assert!(r.new_file_bytes <= o.artifact_bytes);
    assert_eq!(r.new_file_bytes + r.reused_file_bytes, r.file_bytes);
    ShardedPack::open(t.out(), read())
        .unwrap()
        .verify(work())
        .unwrap();
}

#[test]
fn shared_generation_descriptor_corruption_and_downgrade_cannot_supply_exact_values() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let mut o = options();
    o.pack.max_remaining = Some(0);
    s.export_shards(t.out(), o.clone()).unwrap();
    o.pack.max_remaining = None;
    s.extend_shards(t.out(), o).unwrap();
    let pristine = std::fs::read(t.out()).unwrap();
    assert_eq!(&pristine[..8], b"R818GC02");
    let identity = checksum::update(
        checksum::update(
            checksum::update(checksum::update(0, &pristine[16..136]), &pristine[136..152]),
            &pristine[176..179],
        ),
        b"R818GC02",
    );
    for offset in [34, 40, 55] {
        let mut bytes = pristine.clone();
        bytes[256 + offset] ^= 1;
        let crc = checksum::update(
            checksum::update(identity, &0u64.to_le_bytes()),
            &bytes[256..312],
        );
        bytes[312..320].copy_from_slice(&crc.to_le_bytes());
        std::fs::write(t.out(), bytes).unwrap();
        assert!(
            ShardedPack::open(t.out(), read())
                .and_then(|p| p.verify(work()))
                .is_err()
        );
    }
    let mut bytes = pristine.clone();
    bytes[..8].copy_from_slice(b"R818GC01");
    bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
    bytes[184..192].fill(0);
    let crc = checksum::update(0, &bytes[..256]);
    bytes[184..192].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(t.out(), bytes).unwrap();
    assert!(
        ShardedPack::open(t.out(), read())
            .and_then(|p| p.verify(work()))
            .is_err()
    );
    std::fs::write(t.out(), pristine).unwrap();
    assert_eq!(
        ShardedPack::open(t.out(), read())
            .unwrap()
            .verify(work())
            .unwrap()
            .states,
        94
    );
}

#[test]
fn append_verifies_new_rows_against_the_union_before_publication() {
    use redb::ReadableMultimapTable;
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let mut o = options();
    o.pack.max_remaining = Some(2);
    s.export_shards(t.out(), o.clone()).unwrap();
    let catalog = std::fs::read(t.out()).unwrap();
    let files = all_parts(&t);
    let entries = std::fs::read_dir(&t.0).unwrap().count();
    drop(s);
    {
        let db = redb::Database::open(t.db()).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut table = tx
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                    "r818_position_states_v1",
                ))
                .unwrap();
            let (bucket, value) = {
                let (bucket, mut values) = table
                    .range::<&[u8]>(&[4][..]..&[5][..])
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap();
                (
                    bucket.value().to_vec(),
                    values.next().unwrap().unwrap().value().to_vec(),
                )
            };
            let mut rank = [0; 8];
            let width = value.len() - 1;
            rank[8 - width..].copy_from_slice(&value[..width]);
            let size = BoardSize::new(2).unwrap();
            let remaining = shark_engine::tablebase::index::unrank(
                size.edge_count(),
                4,
                u64::from_be_bytes(rank),
            )
            .unwrap();
            let coins = i16::from(
                Graph::from_drawn(size, size.edge_mask() ^ remaining)
                    .unwrap()
                    .coins(),
            );
            let current = i16::from(value[width] as i8);
            assert!(coins > 0);
            let wrong = if current > -coins {
                current - 2
            } else {
                current + 2
            };
            assert!(wrong.abs() <= coins);
            let mut bad = value.clone();
            bad[width] = wrong as i8 as u8;
            table.remove(bucket.as_slice(), value.as_slice()).unwrap();
            table.insert(bucket.as_slice(), bad.as_slice()).unwrap();
        }
        tx.commit().unwrap();
    }
    let s = PositionStore::open(t.db(), open()).unwrap();
    o.pack.max_remaining = None;
    assert!(
        s.extend_shards(t.out(), o)
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    assert_eq!(std::fs::read(t.out()).unwrap(), catalog);
    assert_eq!(all_parts(&t), files);
    assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), entries);
    assert_eq!(
        ShardedPack::open(t.out(), read())
            .unwrap()
            .verify(work())
            .unwrap()
            .states,
        3
    );
}

#[test]
fn decoded_parts_survive_handle_eviction_with_one_open_file() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let mut o = options();
    o.partition_bits = 2;
    s.export_shards(t.out(), o).unwrap();
    let pack = ShardedPack::open(
        t.out(),
        ShardOpenLimits {
            open_parts: 1,
            ..read()
        },
    )
    .unwrap();
    pack.verify(work()).unwrap();
    assert_eq!(pack.probe(pack.root_graph()).unwrap().unwrap().value, 2);
    let before = pack.cache_stats().unwrap();
    assert!(before.part_evictions > 0);
    assert!(before.cached_parts > before.open_parts);
    for _ in 0..32 {
        assert_eq!(pack.probe(pack.root_graph()).unwrap().unwrap().value, 2);
    }
    let after = pack.cache_stats().unwrap();
    assert_eq!(after.part_opens, before.part_opens);
    assert_eq!(after.blocks.block_reads, before.blocks.block_reads);
    assert!(after.part_cache_hits > before.part_cache_hits);
    assert_eq!(after.open_parts, 1);
    assert!(after.cached_parts <= 256);
    assert!(after.cached_payload_bytes <= 1 << 20);
}

#[test]
fn budgets_preserve_the_catalog_and_checkpoint_and_old_generations_remain_readable() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.export_shards(t.out(), options()).unwrap();
    let original = std::fs::read(t.out()).unwrap();
    let old = ShardedPack::open(t.out(), read()).unwrap();
    let old_dir = old.generation_directory().unwrap();
    let entries = std::fs::read_dir(&t.0).unwrap().count();
    let checkpoint = s.status().unwrap();
    for variant in 0..12 {
        let mut o = options();
        match variant {
            0 => o.pack.work.states = 1,
            1 => o.pack.work.work = 1,
            2 => o.pack.work.transitions = 0,
            3 => o.pack.work.time = Some(Duration::ZERO),
            4 => o.pack.work.cancel = Some(Arc::new(AtomicBool::new(true))),
            5 => o.sort.scratch_bytes = 32,
            6 => o.artifact_bytes = 1,
            7 => o.artifact_bytes = 256 + 13 * 2 * 64,
            8 => o.max_part_states = 1,
            9 => o.partition_bits = 17,
            10 => o.sort.merge_fan_in = 1,
            _ => o.pack.block_entries = 0,
        };
        assert!(
            s.export_shards(t.out(), o).is_err(),
            "accepted variant {variant}"
        );
        assert_eq!(std::fs::read(t.out()).unwrap(), original);
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), entries);
        let status = s.status().unwrap();
        assert_eq!(status.transitions, checkpoint.transitions);
        assert_eq!(status.verified, checkpoint.verified);
    }
    assert!(s.export_shards(t.db(), options()).is_err());
    let mut o = options();
    o.partition_bits = 2;
    s.export_shards(t.out(), o).unwrap();
    assert_ne!(std::fs::read(t.out()).unwrap(), original);
    let new = ShardedPack::open(t.out(), read()).unwrap();
    assert_ne!(new.generation_directory().unwrap(), old_dir);
    assert!(old_dir.exists());
    assert_eq!(old.verify(work()).unwrap().states, 94);
    assert_eq!(new.verify(work()).unwrap().states, 94);
}

#[test]
fn solved_prefix_catalogs_have_no_false_opening_certificate() {
    let t = Temp::new();
    let size = BoardSize::new(2).unwrap();
    let s = PositionStore::create_with_hash_bits(
        t.db(),
        size,
        0,
        Normalization::CapturePrefixes,
        open(),
        1,
    )
    .unwrap();
    let mut o = options();
    o.pack.max_remaining = Some(0);
    assert!(s.export_shards(t.out(), o.clone()).is_err());
    let r = s.run(WorkLimits { work: 95, ..work() }).unwrap();
    assert_eq!(r.status.phase, Phase::Solve);
    assert_eq!(r.status.solved, 1);
    assert!(s.export_shards(t.out(), options()).is_err());
    o.pack.work = WorkLimits {
        states: 1,
        work: 1,
        transitions: 0,
        ..work()
    };
    let e = s.export_shards(t.out(), o).unwrap();
    assert_eq!(e.states, 1);
    assert!(!e.source_root_covered);
    let old = ShardedPack::open(t.out(), read()).unwrap();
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
    let before = std::fs::read(t.out()).unwrap();
    let mut o = options();
    o.pack.max_remaining = Some(2);
    assert!(s.export_shards(t.out(), o.clone()).is_err());
    assert_eq!(std::fs::read(t.out()).unwrap(), before);
    s.run(work()).unwrap();
    assert_eq!(s.export_shards(t.out(), o).unwrap().states, 3);
    let pack = ShardedPack::open(t.out(), read()).unwrap();
    assert_eq!(pack.info().unwrap().root_future_margin, None);
    pack.verify(work()).unwrap();
    for drawn in 0..=size.edge_mask() {
        let g = Graph::from_drawn(size, drawn).unwrap();
        let core = Normalization::CapturePrefixes.apply(g, 256);
        if core.key.graph().unwrap().edge_count() <= 2 {
            assert_eq!(
                pack.probe(g).unwrap().unwrap().value,
                s.probe(g).unwrap().unwrap().value
            );
        } else {
            assert!(pack.probe(g).unwrap().is_none());
        }
    }
    let a = Searcher::new(size, 0)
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
    assert!(!a.exact);
    assert_eq!(a.reduced_hits, 0);
    assert_eq!(old.info().unwrap().states, 1);
}

#[test]
fn malformed_catalogs_parts_and_generation_replay_never_supply_exact_values() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.export_shards(t.out(), options()).unwrap();
    let pack = ShardedPack::open(t.out(), read()).unwrap();
    let old_dir = pack.generation_directory().unwrap();
    let original = std::fs::read(t.out()).unwrap();
    drop(pack);
    for offset in [
        0,
        8,
        16,
        136,
        152,
        176,
        177,
        181,
        182,
        184,
        248,
        original.len() - 1,
    ] {
        let mut bytes = original.clone();
        bytes[offset] ^= 0x80;
        std::fs::write(t.out(), bytes).unwrap();
        if let Ok(p) = ShardedPack::open(t.out(), read()) {
            assert!(
                p.verify(work()).is_err(),
                "accepted corrupt offset {offset}"
            );
        }
    }
    std::fs::write(t.out(), &original[..original.len() - 1]).unwrap();
    assert!(ShardedPack::open(t.out(), read()).is_err());
    std::fs::write(t.out(), &original).unwrap();
    s.export_shards(t.out(), options()).unwrap();
    let p = ShardedPack::open(t.out(), read()).unwrap();
    let new_dir = p.generation_directory().unwrap();
    drop(p);
    let old = part_files(&old_dir)[0].clone();
    let relative = old.strip_prefix(&old_dir).unwrap();
    let new = new_dir.join(relative);
    let correct = std::fs::read(&new).unwrap();
    std::fs::copy(&old, &new).unwrap();
    if let Ok(p) = ShardedPack::open(t.out(), read()) {
        assert!(p.verify(work()).is_err());
    }
    std::fs::write(&new, &correct).unwrap();
    let mut bad = correct.clone();
    bad[240] ^= 1;
    let mut header = bad[..256].to_vec();
    header[184..192].fill(0);
    let crc = checksum::update(0, &header);
    bad[184..192].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&new, bad).unwrap();
    if let Ok(p) = ShardedPack::open(t.out(), read()) {
        assert!(p.verify(work()).is_err());
    }
    std::fs::write(&new, correct).unwrap();
    assert_eq!(
        ShardedPack::open(t.out(), read())
            .unwrap()
            .verify(work())
            .unwrap()
            .states,
        94
    );
}

#[test]
fn valid_part_checksums_do_not_certify_a_false_root_score() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.export_shards(t.out(), options()).unwrap();
    let p = ShardedPack::open(t.out(), read()).unwrap();
    let root = p.generation_directory().unwrap();
    drop(p);
    let path = part_files(&root)
        .into_iter()
        .find(|p| p.parent().unwrap().file_name().unwrap() == "0c")
        .unwrap();
    let mut b = std::fs::read(&path).unwrap();
    let index = u64::from_le_bytes(b[152..160].try_into().unwrap()) as usize;
    let ordinal = u64::from_le_bytes(b[144..152].try_into().unwrap()) - 1;
    let base = index + ordinal as usize * 81;
    let offset = u64::from_le_bytes(b[base + 49..base + 57].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(b[base + 57..base + 61].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(b[base + 61..base + 65].try_into().unwrap());
    assert_eq!(b[offset + len - 1], 2);
    b[offset + len - 1] = 0;
    let mut identity = checksum::update(0, &b[16..136]);
    identity = checksum::update(identity, &b[179..182]);
    identity = checksum::update(identity, &b[182..184]);
    identity = checksum::update(identity, &b[240..256]);
    let seed = checksum::update(identity, &ordinal.to_le_bytes());
    let crc = checksum::update(
        checksum::update(seed, &count.to_le_bytes()),
        &b[offset..offset + len],
    );
    b[base + 65..base + 73].copy_from_slice(&crc.to_le_bytes());
    let crc = checksum::update(seed, &b[base..base + 73]);
    b[base + 73..base + 81].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(path, b).unwrap();
    assert!(
        ShardedPack::open(t.out(), read())
            .err()
            .unwrap()
            .to_string()
            .contains("Bellman")
    );
}

#[test]
fn a_forced_five_board_prefix_keeps_its_offset_in_a_one_part_catalog() {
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
    let p = position(size, size.edge_mask() ^ remaining);
    let s = PositionStore::create(
        t.db(),
        size,
        p.drawn(),
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    s.run(work()).unwrap();
    let mut o = options();
    o.partition_bits = 0;
    assert_eq!(s.export_shards(t.out(), o).unwrap().states, 1);
    let pack = ShardedPack::open(t.out(), read()).unwrap();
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

#[test]
fn false_source_scores_discard_the_new_generation_and_keep_the_prior_catalog() {
    use redb::ReadableMultimapTable;
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.export_shards(t.out(), options()).unwrap();
    let original = std::fs::read(t.out()).unwrap();
    let entries = std::fs::read_dir(&t.0).unwrap().count();
    drop(s);
    {
        let db = redb::Database::open(t.db()).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut states = tx
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                    "r818_position_states_v1",
                ))
                .unwrap();
            let (key, value) = {
                let (k, mut values) = states.iter().unwrap().next_back().unwrap().unwrap();
                (
                    k.value().to_vec(),
                    values.next().unwrap().unwrap().value().to_vec(),
                )
            };
            let mut bad = value.clone();
            *bad.last_mut().unwrap() = 0;
            states.remove(key.as_slice(), value.as_slice()).unwrap();
            states.insert(key.as_slice(), bad.as_slice()).unwrap();
        }
        tx.commit().unwrap();
    }
    let s = PositionStore::open(t.db(), open()).unwrap();
    assert!(
        s.export_shards(t.out(), options())
            .unwrap_err()
            .to_string()
            .contains("Bellman")
    );
    assert_eq!(std::fs::read(t.out()).unwrap(), original);
    assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), entries);
    assert_eq!(
        ShardedPack::open(t.out(), read())
            .unwrap()
            .verify(work())
            .unwrap()
            .states,
        94
    );
}

#[test]
fn separate_processes_share_a_catalog_while_its_mutable_source_is_locked() {
    const INPUT: &str = "R818_TEST_SHARD_CATALOG";
    if let Some(path) = std::env::var_os(INPUT) {
        let pack = ShardedPack::open(path, read()).unwrap();
        let ready = PathBuf::from(std::env::var_os("R818_TEST_SHARD_READY").unwrap());
        let go = PathBuf::from(std::env::var_os("R818_TEST_SHARD_GO").unwrap());
        std::fs::write(ready, b"ready").unwrap();
        let start = std::time::Instant::now();
        while !go.exists() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(pack.verify(work()).unwrap().states, 94);
        return;
    }
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    s.export_shards(t.out(), options()).unwrap();
    let before = std::fs::read(t.out()).unwrap();
    let go = t.0.join("go");
    let ready = [t.0.join("ready0"), t.0.join("ready1")];
    let mut children = Vec::new();
    for path in &ready {
        children.push(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "separate_processes_share_a_catalog_while_its_mutable_source_is_locked",
                    "--nocapture",
                ])
                .env(INPUT, t.out())
                .env("R818_TEST_SHARD_READY", path)
                .env("R818_TEST_SHARD_GO", &go)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let start = std::time::Instant::now();
    while !ready.iter().all(|p| p.exists()) {
        assert!(start.elapsed() < Duration::from_secs(10));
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
    assert_eq!(std::fs::read(t.out()).unwrap(), before);
    assert_eq!(s.status().unwrap().root_future_margin, Some(2));
}
