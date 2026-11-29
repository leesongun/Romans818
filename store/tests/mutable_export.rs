use shark_engine::{
    BoardSize, Player, Position,
    topology::{Graph, capture::Normalization, census::ExactGraphSource, physical_action},
};
use shark_store::{
    MutableLimits, MutableOpenLimits, OpenLimits, Phase, PositionStore, ShardedPositionStore, Stop,
    WorkLimits,
    pack::{
        ExportOptions, Pack, PackOpenLimits, SortLimits,
        sharded::{ShardExportOptions, ShardOpenLimits, ShardedPack},
    },
    positions::{
        PositionExportOptions,
        jobs::{JobExportOptions, JobSolveOptions, solve_job},
    },
};
use std::{
    collections::{BTreeMap, HashMap},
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
        static N: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "r818-mutable-publish-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn source(&self) -> PathBuf {
        self.0.join("index")
    }
    fn pack(&self) -> PathBuf {
        self.0.join("out.r818gp")
    }
    fn catalog(&self) -> PathBuf {
        let root = self.0.join("published");
        std::fs::create_dir_all(&root).unwrap();
        root.join("catalog.r818gs")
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
fn limits() -> MutableLimits {
    MutableLimits {
        work: work(),
        apply_shards: 10000,
        ..Default::default()
    }
}
fn open() -> MutableOpenLimits {
    MutableOpenLimits {
        cache_bytes: 5 << 20,
        open_shards: 4,
        shard_file_bytes: 16 << 20,
        control_file_bytes: 64 << 20,
        ..Default::default()
    }
}
fn sorting() -> SortLimits {
    SortLimits {
        buffer_bytes: 50,
        scratch_bytes: 1 << 20,
        merge_fan_in: 2,
    }
}
fn pack_options() -> PositionExportOptions {
    PositionExportOptions {
        pack: ExportOptions {
            block_entries: 2,
            work: work(),
            ..Default::default()
        },
        sort: sorting(),
    }
}
fn shards(bits: u8) -> ShardExportOptions {
    ShardExportOptions {
        pack: pack_options().pack,
        sort: sorting(),
        partition_bits: bits,
        artifact_bytes: 1 << 20,
        max_part_states: 10000,
    }
}
fn reader() -> ShardOpenLimits {
    ShardOpenLimits {
        cache_bytes: 1 << 20,
        open_parts: 1,
        ..Default::default()
    }
}
fn plain_open() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..Default::default()
    }
}
fn source(t: &Temp, policy: Normalization, hash: u8, bits: u8) -> ShardedPositionStore {
    let s = ShardedPositionStore::create_with_hash_bits(
        t.source(),
        BoardSize::new(2).unwrap(),
        0,
        policy,
        bits,
        hash,
        open(),
    )
    .unwrap();
    assert_eq!(s.run(limits()).unwrap().stopped, Stop::Complete);
    s
}
fn absolute(p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) -> i16 {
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
        let v = absolute(child, memo);
        best = if p.player() == Player::Zero {
            best.max(v)
        } else {
            best.min(v)
        };
    }
    memo.insert(key, best);
    best
}
fn position(size: BoardSize, drawn: u64) -> Position {
    let mut p = Position::new(size);
    for edge in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << edge.index(size).unwrap()) != 0 {
            p.play(edge).unwrap();
        }
    }
    Position::from_parts(size, drawn, [0, p.completed_boxes()], Player::Zero).unwrap()
}
fn check(s: &dyn ExactGraphSource, p: Position, memo: &mut HashMap<(u64, u8, Player), i16>) {
    let expected = absolute(p, memo);
    let probe = s.probe(Graph::from_position(p)).unwrap().unwrap();
    let margin = p.margin()
        + if p.player() == Player::Zero {
            probe.value
        } else {
            -probe.value
        };
    assert_eq!(margin, expected, "mask {:x}", p.drawn());
    if let Some(action) = probe.best {
        let mut child = p;
        child.play(physical_action(p, action).unwrap()).unwrap();
        assert_eq!(absolute(child, memo), expected);
    } else {
        assert!(p.is_over());
    }
}
fn snapshot(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, p: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(p).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(base).unwrap().into(),
                    std::fs::read(p).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(path, path, &mut out);
    out
}

#[test]
fn direct_packs_match_the_single_file_reference_and_shards_preserve_all_small_values_and_moves() {
    for (policy, hash, input_bits, output_bits) in [
        (Normalization::CapturePrefixes, 64, 2, 1),
        (Normalization::None, 0, 0, 0),
    ] {
        let t = Temp::new();
        let s = source(&t, policy, hash, input_bits);
        let before = s.status().unwrap().source;
        let r = s.export_pack(t.pack(), pack_options()).unwrap();
        assert_eq!(r.pack.states, before.states);
        assert!(r.sort.max_open_runs <= 2);
        let reference = PositionStore::create_with_hash_bits(
            t.0.join("reference.db"),
            BoardSize::new(2).unwrap(),
            0,
            policy,
            plain_open(),
            hash,
        )
        .unwrap();
        assert_eq!(reference.run(work()).unwrap().stopped, Stop::Complete);
        let expected = t.0.join("reference.pack");
        reference.export_pack(&expected, pack_options()).unwrap();
        assert_eq!(
            std::fs::read(t.pack()).unwrap(),
            std::fs::read(expected).unwrap()
        );
        let p = Pack::open(t.pack(), PackOpenLimits::default()).unwrap();
        assert_eq!(p.verify(work()).unwrap().states, before.states);
        let r = s.export_shards(t.catalog(), shards(output_bits)).unwrap();
        assert_eq!(r.states, before.states);
        let published = ShardedPack::open(t.catalog(), reader()).unwrap();
        assert_eq!(published.verify(work()).unwrap().states, before.states);
        let mut memo = HashMap::new();
        let size = BoardSize::new(2).unwrap();
        for drawn in 0..=size.edge_mask() {
            let p = position(size, drawn);
            for player in [Player::Zero, Player::One] {
                let p = Position::from_parts(size, drawn, p.scores(), player).unwrap();
                check(&published, p, &mut memo);
            }
        }
        let after = s.status().unwrap().source;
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
        assert!(s.status().unwrap().peak_open_shards <= open().open_shards);
    }
}

#[test]
fn incremental_routes_reuse_a_lower_prefix_keep_old_readers_and_noop_without_writing() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64, 1);
    let mut o = shards(3);
    o.pack.max_remaining = Some(3);
    let first = s.export_shards(t.catalog(), o.clone()).unwrap();
    assert!(!first.source_root_covered);
    let old = ShardedPack::open(t.catalog(), reader()).unwrap();
    let size = BoardSize::new(2).unwrap();
    let old_root = Graph::from_drawn(size, size.edge_mask() ^ (1 | (1 << 6))).unwrap();
    let old_value = old.probe(old_root).unwrap().unwrap().value;
    o.pack.max_remaining = Some(6);
    let mid = s.extend_shards(t.catalog(), o.clone()).unwrap();
    assert_eq!(mid.reused_states, first.states);
    assert!(mid.new_states > 0);
    o.pack.max_remaining = None;
    let full = s.extend_shards(t.catalog(), o.clone()).unwrap();
    assert_eq!(full.states, 94);
    assert_eq!(full.reused_states, mid.states);
    assert!(full.source_root_covered);
    assert_eq!(old.probe(old_root).unwrap().unwrap().value, old_value);
    assert_eq!(old.info().unwrap().states, first.states);
    assert!(old.probe(s.root_graph()).unwrap().is_none());
    let p = ShardedPack::open(t.catalog(), reader()).unwrap();
    assert_eq!(p.verify(work()).unwrap().states, 94);
    assert_eq!(p.probe(s.root_graph()).unwrap().unwrap().value, 2);
    let before = snapshot(t.catalog().parent().unwrap());
    o.pack.work.work = 0;
    o.pack.work.states = 0;
    let noop = s.extend_shards(t.catalog(), o).unwrap();
    assert_eq!(noop.new_states, 0);
    assert_eq!(noop.new_file_bytes, 0);
    assert_eq!(snapshot(t.catalog().parent().unwrap()), before);
}

fn solve_one(s: &ShardedPositionStore) {
    let mut one = limits();
    one.work.work = 1;
    s.run(one).unwrap();
    let mut drain = limits();
    drain.work.work = 0;
    s.run(drain).unwrap();
    assert!(!s.status().unwrap().pending);
}
#[test]
fn pending_census_and_stale_epochs_cannot_publish_but_a_fresh_solved_prefix_can() {
    let t = Temp::new();
    let mut s = ShardedPositionStore::create(
        t.source(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        1,
        open(),
    )
    .unwrap();
    assert!(s.export_pack(t.pack(), pack_options()).is_err());
    let mut pending = limits();
    pending.apply_shards = 0;
    s.run(pending).unwrap();
    assert!(s.status().unwrap().pending);
    let mut lower = shards(2);
    lower.pack.max_remaining = Some(0);
    assert!(s.export_shards(t.catalog(), lower.clone()).is_err());
    s.census(limits()).unwrap();
    assert_eq!(s.status().unwrap().source.phase, Phase::Solve);
    assert!(s.export_shards(t.catalog(), lower.clone()).is_err());
    solve_one(&s);
    let first = s.export_shards(t.catalog(), lower.clone()).unwrap();
    assert_eq!(first.states, 1);
    assert!(!first.source_root_covered);
    s.restart_solving(false).unwrap();
    let before = snapshot(t.catalog().parent().unwrap());
    assert!(s.extend_shards(t.catalog(), lower.clone()).is_err());
    assert_eq!(snapshot(t.catalog().parent().unwrap()), before);
    let mut pack = pack_options();
    pack.pack.max_remaining = Some(0);
    assert!(s.export_pack(t.pack(), pack.clone()).is_err());
    solve_one(&s);
    assert_eq!(s.export_pack(t.pack(), pack).unwrap().pack.states, 1);
    assert_eq!(s.extend_shards(t.catalog(), lower).unwrap().new_states, 0);
    assert!(
        s.export_pack(t.source().join("control.r818db"), pack_options())
            .is_err()
    );
    assert_eq!(s.run(limits()).unwrap().stopped, Stop::Complete);
}

#[test]
fn quotas_cancellation_and_false_scores_preserve_published_artifacts() {
    use redb::ReadableTable;
    let t = Temp::new();
    let s = source(&t, Normalization::None, 64, 0);
    s.export_pack(t.pack(), pack_options()).unwrap();
    s.export_shards(t.catalog(), shards(0)).unwrap();
    let before = snapshot(t.catalog().parent().unwrap());
    let pack_before = std::fs::read(t.pack()).unwrap();
    for case in 0..7 {
        let mut o = shards(0);
        match case {
            0 => o.pack.work.states = 1,
            1 => o.max_part_states = 1,
            2 => o.sort.scratch_bytes = 1,
            3 => o.artifact_bytes = 1,
            4 => o.pack.work.transitions = 1,
            5 => o.pack.work.time = Some(Duration::ZERO),
            _ => o.pack.work.cancel = Some(Arc::new(AtomicBool::new(true))),
        }
        assert!(
            s.export_shards(t.catalog(), o).is_err(),
            "quota case {case}"
        );
        assert_eq!(snapshot(t.catalog().parent().unwrap()), before);
    }
    let mut bad = pack_options();
    bad.sort.scratch_bytes = 1;
    assert!(s.export_pack(t.pack(), bad).is_err());
    assert_eq!(std::fs::read(t.pack()).unwrap(), pack_before);
    drop(s);
    // Change a structurally valid root score, retaining the database checksums
    // and revision. Publication must check the actual Bellman recurrence.
    let file = t.source().join("parts/0c/0000.r818ms");
    let db = redb::Database::open(file).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut rows = tx
            .open_table(redb::TableDefinition::<&[u8], u8>::new(
                "r818_mutable_rows_v1",
            ))
            .unwrap();
        let key = rows
            .iter()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .0
            .value()
            .to_vec();
        rows.insert(key.as_slice(), 0).unwrap();
    }
    tx.commit().unwrap();
    drop(db);
    let s = ShardedPositionStore::open(t.source(), open()).unwrap();
    assert!(s.export_pack(t.pack(), pack_options()).is_err());
    assert_eq!(std::fs::read(t.pack()).unwrap(), pack_before);
    assert!(s.export_shards(t.catalog(), shards(0)).is_err());
    assert_eq!(snapshot(t.catalog().parent().unwrap()), before);
}

#[test]
fn only_a_tiny_five_board_tail_is_published_and_matches_absolute_score_minimax() {
    let t = Temp::new();
    let size = BoardSize::FIVE;
    let root = size.edge_mask() ^ 15;
    let s = ShardedPositionStore::create(t.source(), size, root, Normalization::None, 1, open())
        .unwrap();
    assert_eq!(s.run(limits()).unwrap().stopped, Stop::Complete);
    assert!(s.status().unwrap().source.states <= 16);
    s.export_pack(t.pack(), pack_options()).unwrap();
    s.export_shards(t.catalog(), shards(2)).unwrap();
    let pack = Pack::open(t.pack(), PackOpenLimits::default()).unwrap();
    let published = ShardedPack::open(t.catalog(), reader()).unwrap();
    pack.verify(work()).unwrap();
    published.verify(work()).unwrap();
    let mut memo = HashMap::new();
    for added in 0..16 {
        let p = position(size, root | added);
        check(&pack, p, &mut memo);
        check(&published, p, &mut memo);
    }
}

#[test]
fn native_published_lower_shards_feed_an_existing_independent_worker() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64, 1);
    let mut lower = shards(1);
    lower.pack.max_remaining = Some(1);
    s.export_shards(t.catalog(), lower).unwrap();
    let original = PositionStore::create(
        t.0.join("jobs-source.db"),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        plain_open(),
    )
    .unwrap();
    original.census(work()).unwrap();
    let mut one = work();
    one.work = 1;
    original.run(one).unwrap();
    let jobs = t.0.join("jobs");
    let r = original
        .export_jobs(
            &jobs,
            JobExportOptions {
                work: work(),
                partition_bits: 1,
                task_states: 10,
                max_tasks: 10,
                artifact_bytes: 1 << 20,
            },
        )
        .unwrap();
    assert_eq!(r.layer, 2);
    for (i, name) in std::fs::read_to_string(jobs.join("jobs.txt"))
        .unwrap()
        .lines()
        .enumerate()
    {
        let job = jobs.join(name);
        let result = t.0.join(format!("result-{i}"));
        let r = solve_job(
            &job,
            Some(&t.catalog()),
            &result,
            JobSolveOptions {
                work: work(),
                reader: reader(),
                artifact_bytes: 1 << 20,
                reuse_snapshot: false,
            },
        )
        .unwrap();
        assert_eq!(r.layer, 2);
        assert!(original.ingest_job(job, result, work()).unwrap().complete());
    }
    assert_eq!(original.run(work()).unwrap().stopped, Stop::Complete);
    assert_eq!(original.status().unwrap().root_future_margin, Some(2));
}
