use redb::{ReadableTable, ReadableTableMetadata};
use shark_engine::{
    BoardSize, Player, Position, checksum,
    tablebase::index,
    topology::{Graph, capture::Normalization, physical_action},
};
use shark_store::{
    MutableLimits, MutableOpenLimits, Phase, ShardedPositionStore, Stop, WorkLimits,
    pack::sharded::{ShardExportOptions, ShardOpenLimits},
    positions::{
        PositionExportOptions,
        jobs::{
            BundleSolveOptions, JobSolveOptions, PrepareOptions, RetireOptions, RetireReport,
            solve_bundle, solve_job,
        },
    },
};
use std::{
    collections::{HashMap, HashSet},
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
        let p = std::env::temp_dir().join(format!(
            "r818-native-worker-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn source(&self) -> PathBuf {
        self.0.join("source")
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
        batch_states: 16,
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
        cache_bytes: 33 << 20,
        open_shards: 32,
        shard_file_bytes: 16 << 20,
        control_file_bytes: 64 << 20,
        ..Default::default()
    }
}
fn reader() -> ShardOpenLimits {
    ShardOpenLimits {
        cache_bytes: 1 << 20,
        open_parts: 1,
        ..Default::default()
    }
}
fn prepare(bits: u8) -> PrepareOptions {
    let mut p = PrepareOptions::default();
    p.export.jobs.work = work();
    p.export.jobs.work.work = 8;
    p.export.jobs.partition_bits = bits;
    p.export.jobs.task_states = 3;
    p.export.jobs.max_tasks = 1000;
    p.export.jobs.artifact_bytes = 1 << 20;
    p.export.volume_bytes = 600;
    p.export.index_scratch_bytes = 32;
    p.seal_copy_bytes = 32;
    p
}
fn source(t: &Temp, policy: Normalization, hash: u8) -> ShardedPositionStore {
    let s = ShardedPositionStore::create_with_hash_bits(
        t.source(),
        BoardSize::new(2).unwrap(),
        0,
        policy,
        hash.min(1),
        hash,
        open(),
    )
    .unwrap();
    assert_eq!(s.census(limits()).unwrap().stopped, Stop::PhaseBoundary);
    s
}
fn published(s: &ShardedPositionStore, t: &Temp, layer: u8, bits: u8) -> Option<PathBuf> {
    if layer == 0 {
        return None;
    }
    let path = t.0.join("lower.r818gs");
    let mut o = ShardExportOptions::default();
    o.pack.work = work();
    o.pack.max_remaining = Some(layer - 1);
    o.partition_bits = bits;
    o.sort.buffer_bytes = 50;
    o.sort.merge_fan_in = 2;
    o.sort.scratch_bytes = 1 << 20;
    o.artifact_bytes = 1 << 20;
    s.extend_shards(&path, o).unwrap();
    Some(path)
}
fn solve(input: &Path, result: &Path, lower: Option<&Path>) {
    let mut w = work();
    w.work = 2;
    for _ in 0..1000 {
        let r = solve_bundle(
            input,
            lower,
            result,
            BundleSolveOptions {
                work: w.clone(),
                reader: reader(),
                result_data_bytes: 1 << 20,
                reuse_snapshot: false,
            },
        )
        .unwrap();
        if r.complete {
            return;
        }
        assert_eq!(r.stopped, Stop::WorkBudget);
        assert!(r.computed > 0);
    }
    panic!("worker did not finish bounded small volume");
}
fn pipeline(s: &ShardedPositionStore, t: &Temp, bits: u8) {
    pipeline_retiring(s, t, bits, false)
}
fn pipeline_retiring(s: &ShardedPositionStore, t: &Temp, bits: u8, retire: bool) {
    let mut retired = HashSet::new();
    for layer in 0..=60 {
        if s.status().unwrap().source.phase != Phase::Solve {
            break;
        }
        let package = t.0.join(format!("layer-{layer}"));
        let mut actual = None;
        for _ in 0..1000 {
            let r = s.prepare_stream(&package, prepare(bits)).unwrap();
            if r.complete {
                assert_eq!(r.journal_bytes, 1040);
                let bytes = std::fs::read(package.join("preparation.r818db")).unwrap();
                assert_eq!(&bytes[..8], b"R818PC01");
            } else {
                assert!(r.journal_bytes > 1040);
                assert_eq!(r.reclaimed_journal_bytes, 0);
            }
            actual.get_or_insert(r.layer);
            let lower = published(s, t, r.layer, bits);
            let listing = std::fs::read_to_string(package.join("volumes.txt")).unwrap();
            for relative in listing.lines() {
                let input = package.join(relative);
                let output = t.0.join(format!(
                    "results-{layer}-{}",
                    Path::new(relative).file_stem().unwrap().to_str().unwrap()
                ));
                if retired.contains(&input) {
                    let replay = s
                        .retire_bundle(&input, &output, RetireOptions::default())
                        .unwrap();
                    assert!(replay.complete && replay.removed_files == 0);
                    continue;
                }
                solve(&input, &output, lower.as_deref());
                let mut one = limits();
                one.work.work = 1;
                let mut done = false;
                for _ in 0..1000 {
                    let i = s.ingest_bundle(&input, &output, one.clone()).unwrap();
                    assert!(i.status.peak_open_shards <= open().open_shards);
                    if i.complete {
                        done = true;
                        break;
                    }
                    assert!(i.applied > 0 || i.work > 0 && i.status.pending, "{i:?}");
                }
                assert!(done);
                let replay = s.ingest_bundle(&input, &output, limits()).unwrap();
                assert!(replay.complete);
                assert_eq!(replay.applied, 0);
                if retire {
                    let r = s
                        .retire_bundle(&input, &output, RetireOptions::default())
                        .unwrap();
                    assert!(r.complete && r.removed_files == 2);
                    assert!(!input.exists() && !output.exists());
                    retired.insert(input);
                }
            }
            if r.complete {
                break;
            }
            assert!(r.progressed);
        }
        assert!(actual.is_some());
    }
    let before = s.status().unwrap();
    assert_eq!(before.source.phase, Phase::Verify);
    assert_eq!(before.source.verified, 0);
    assert!(s.probe(s.root_graph()).is_err());
    let r = s.run(limits()).unwrap();
    assert_eq!(r.stopped, Stop::Complete);
    assert_eq!(r.work, before.source.states);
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
    for mv in p.legal_moves() {
        let mut c = p;
        c.play(mv).unwrap();
        let v = score(c, m);
        best = if p.player() == Player::Zero {
            best.max(v)
        } else {
            best.min(v)
        };
    }
    m.insert(key, best);
    best
}
fn check_all(s: &ShardedPositionStore) {
    let size = BoardSize::new(2).unwrap();
    let mut memo = HashMap::new();
    for drawn in 0..=size.edge_mask() {
        let mut p = Position::new(size);
        for mv in p.legal_moves().collect::<Vec<_>>() {
            if drawn & (1 << mv.index(size).unwrap()) != 0 {
                p.play(mv).unwrap();
            }
        }
        for player in [Player::Zero, Player::One] {
            let p = Position::from_parts(size, drawn, [0, p.completed_boxes()], player).unwrap();
            let expected = score(p, &mut memo);
            let v = s.probe(Graph::from_position(p)).unwrap().unwrap();
            assert_eq!(
                p.margin()
                    + if player == Player::Zero {
                        v.value
                    } else {
                        -v.value
                    },
                expected
            );
            if let Some(action) = v.best {
                let mut c = p;
                c.play(physical_action(p, action).unwrap()).unwrap();
                assert_eq!(score(c, &mut memo), expected);
            }
        }
    }
}

#[test]
fn packed_native_workers_solve_both_small_policies_and_every_move_matches_independent_minimax() {
    for (policy, hash) in [
        (Normalization::CapturePrefixes, 64),
        (Normalization::None, 0),
    ] {
        let t = Temp::new();
        let s = source(&t, policy, hash);
        pipeline(&s, &t, hash.min(1));
        check_all(&s);
        let mut o = PositionExportOptions::default();
        o.pack.work = work();
        o.sort.buffer_bytes = 50;
        o.sort.scratch_bytes = 1 << 20;
        o.sort.merge_fan_in = 2;
        s.export_pack(t.0.join("proof.pack"), o).unwrap();
        assert_eq!(s.status().unwrap().source.root_future_margin, Some(2));
    }
}

fn root_volume(s: &ShardedPositionStore, t: &Temp) -> (PathBuf, PathBuf) {
    let package = t.0.join("root-input");
    let mut o = prepare(s.hash_bits().min(1));
    o.export.jobs.work = work();
    let p = s.prepare_stream(&package, o).unwrap();
    assert!(p.complete);
    assert_eq!(p.layer, 0);
    let list = std::fs::read_to_string(package.join("volumes.txt")).unwrap();
    let input = package.join(list.trim());
    let result = t.0.join("root-result");
    solve(&input, &result, None);
    (input, result)
}
#[test]
fn worker_receipt_link_is_required_and_redo_commits_receipt_with_source_progress() {
    let t = Temp::new();
    let s = source(&t, Normalization::CapturePrefixes, 64);
    let (input, result) = root_volume(&s, &t);
    let mut only = limits();
    only.apply_shards = 0;
    let r = s.ingest_bundle(&input, &result, only).unwrap();
    assert!(!r.complete && r.status.pending);
    assert_eq!(r.applied, 0);
    assert_eq!(r.status.source.solved, 0);
    drop(s);
    const M: redb::TableDefinition<u8, &[u8]> = redb::TableDefinition::new("r818_mutable_meta_v1");
    const R: redb::TableDefinition<&[u8], &[u8]> =
        redb::TableDefinition::new("r818_mutable_jobs_v1");
    let control = t.source().join("control.r818db");
    let db = redb::Database::open(&control).unwrap();
    let hook = {
        let tx = db.begin_read().unwrap();
        assert_eq!(tx.open_table(R).unwrap().len().unwrap(), 0);
        let m = tx.open_table(M).unwrap();
        assert_eq!(m.get(4).unwrap().unwrap().value().len(), 258);
        m.get(6).unwrap().unwrap().value().to_vec()
    };
    let tx = db.begin_write().unwrap();
    {
        tx.open_table(M).unwrap().remove(6).unwrap();
    }
    tx.commit().unwrap();
    drop(db);
    assert!(ShardedPositionStore::open(t.source(), open()).is_err());
    let db = redb::Database::open(&control).unwrap();
    let tx = db.begin_write().unwrap();
    {
        tx.open_table(M)
            .unwrap()
            .insert(6, hook.as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    drop(db);
    let s = ShardedPositionStore::open(t.source(), open()).unwrap();
    let mut drain = limits();
    drain.work.work = 0;
    let r = s.run(drain).unwrap();
    assert!(!r.status.pending);
    assert_eq!(r.status.source.solved, 1);
    drop(s);
    let db = redb::Database::open(&control).unwrap();
    {
        let tx = db.begin_read().unwrap();
        let m = tx.open_table(M).unwrap();
        assert!(m.get(4).unwrap().is_none() && m.get(6).unwrap().is_none());
        let r = tx.open_table(R).unwrap();
        assert_eq!(r.len().unwrap(), 1);
        let (_, v) = r.iter().unwrap().next().unwrap().unwrap();
        assert_eq!(
            u64::from_le_bytes(v.value()[512..520].try_into().unwrap()),
            1
        );
    }
    drop(db);
    let s = ShardedPositionStore::open(t.source(), open()).unwrap();
    let r = s.ingest_bundle(input, result, limits()).unwrap();
    assert!(r.complete);
    assert_eq!(r.applied, 0);
    assert_eq!(r.status.source.solved, 1);
}

#[test]
fn old_epoch_completed_receipts_are_rejected_and_new_epoch_preparation_keeps_census() {
    let t = Temp::new();
    let mut s = source(&t, Normalization::CapturePrefixes, 64);
    let (input, result) = root_volume(&s, &t);
    assert!(s.ingest_bundle(&input, &result, limits()).unwrap().complete);
    let census = s.status().unwrap().source.expanded;
    s.restart_solving(false).unwrap();
    assert!(s.ingest_bundle(&input, &result, limits()).is_err());
    assert!(
        s.prepare_stream(t.0.join("root-input"), prepare(1))
            .is_err()
    );
    assert_eq!(s.status().unwrap().source.expanded, census);
    pipeline(&s, &t, 1);
    assert_eq!(s.status().unwrap().source.solve_epoch, 1);
}

fn first_job(volume: &Path, output: &Path) -> Vec<u8> {
    let bytes = std::fs::read(volume).unwrap();
    let index = u64::from_le_bytes(bytes[216..224].try_into().unwrap()) as usize;
    let offset = u64::from_le_bytes(bytes[index..index + 8].try_into().unwrap()) as usize;
    let len = u64::from_le_bytes(bytes[index + 8..index + 16].try_into().unwrap()) as usize;
    let job = bytes[offset..offset + len].to_vec();
    std::fs::write(output, &job).unwrap();
    job
}
fn result_seed(b: &[u8]) -> u64 {
    let mut crc = checksum::update(0, &b[16..168]);
    crc = checksum::update(crc, &b[168..184]);
    crc = checksum::update(crc, &b[184..186]);
    crc = checksum::update(
        crc,
        &u64::from(u16::from_le_bytes(b[186..188].try_into().unwrap())).to_le_bytes(),
    );
    crc = checksum::update(crc, &b[200..208]);
    let epoch = u64::from_le_bytes(b[248..256].try_into().unwrap());
    if epoch != 0 {
        crc = checksum::update(checksum::update(crc, b"R818JOB2"), &epoch.to_le_bytes());
    }
    checksum::update(crc, &b[216..224])
}
#[test]
fn checksum_valid_false_worker_score_never_becomes_exact_and_verified_prefix_recovery_repairs_it() {
    let t = Temp::new();
    let mut s = source(&t, Normalization::CapturePrefixes, 64);
    let mut one = limits();
    one.work.work = 1;
    s.run(one).unwrap();
    let lower = published(&s, &t, 2, 0).unwrap();
    let package = t.0.join("layer2");
    let mut p = prepare(0);
    p.export.jobs.work = work();
    p.export.volume_bytes = 4096;
    p.export.jobs.task_states = 1000;
    assert!(s.prepare_stream(&package, p).unwrap().complete);
    let list = std::fs::read_to_string(package.join("volumes.txt")).unwrap();
    let input = package.join(list.trim());
    let job = t.0.join("task");
    let job_bytes = first_job(&input, &job);
    let result = t.0.join("result");
    solve_job(
        &job,
        Some(&lower),
        &result,
        JobSolveOptions {
            work: work(),
            reader: reader(),
            artifact_bytes: 1 << 20,
            reuse_snapshot: false,
        },
    )
    .unwrap();
    let mut b = std::fs::read(&result).unwrap();
    let rank = u64::from(job_bytes[256]);
    let remaining = index::unrank(12, 2, rank).unwrap();
    let coins = Graph::from_drawn(
        BoardSize::new(2).unwrap(),
        BoardSize::new(2).unwrap().edge_mask() ^ remaining,
    )
    .unwrap()
    .coins() as i8;
    b[256] = if b[256] as i8 == coins {
        (-coins) as u8
    } else {
        coins as u8
    };
    let crc = checksum::update(result_seed(&b), &b[256..]);
    b[208..216].copy_from_slice(&crc.to_le_bytes());
    b[224..232].fill(0);
    let crc = checksum::update(0, &b[..256]);
    b[224..232].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&result, b).unwrap();
    assert!(s.ingest_job(&job, &result, limits()).unwrap().complete());
    assert!(
        s.retire_job(&job, &result, RetireOptions::default())
            .unwrap()
            .complete
    );
    assert!(!job.exists() && !result.exists());
    assert!(s.probe(s.root_graph()).is_err());
    assert!(s.run(limits()).is_err());
    let status = s.status().unwrap();
    assert_eq!(status.source.phase, Phase::Verify);
    assert!(status.source.verified > 0);
    let kept = status.source.verified;
    let states = status.source.states;
    s.restart_solving(true).unwrap();
    let r = s.run(limits()).unwrap();
    assert_eq!(r.stopped, Stop::Complete);
    assert_eq!(r.work, 2 * (states - kept));
    assert_eq!(r.status.source.root_future_margin, Some(2));
    assert!(s.retire_job(job, result, RetireOptions::default()).is_err());
}

#[test]
fn packed_native_worker_tail_has_only_four_remaining_five_board_edges() {
    let t = Temp::new();
    let size = BoardSize::FIVE;
    let root = size.edge_mask() ^ 15;
    assert_eq!(Graph::from_drawn(size, root).unwrap().edge_count(), 4);
    let s = ShardedPositionStore::create(t.source(), size, root, Normalization::None, 1, open())
        .unwrap();
    s.census(limits()).unwrap();
    assert!(s.status().unwrap().source.states <= 16);
    pipeline_retiring(&s, &t, 1, true);
    let mut memo = HashMap::new();
    for added in 0..16 {
        let drawn = root | added;
        let mut p = Position::new(size);
        for mv in p.legal_moves().collect::<Vec<_>>() {
            if drawn & (1 << mv.index(size).unwrap()) != 0 {
                p.play(mv).unwrap();
            }
        }
        let p = Position::from_parts(size, drawn, [0, p.completed_boxes()], Player::Zero).unwrap();
        let v = s.probe(Graph::from_position(p)).unwrap().unwrap();
        assert_eq!(p.margin() + v.value, score(p, &mut memo));
    }
}

fn marker(input: &Path) -> PathBuf {
    let mut name = input.file_name().unwrap().to_os_string();
    name.push(".retired");
    input.with_file_name(name)
}
fn root_pair(s: &ShardedPositionStore, t: &Temp, packed: bool) -> (PathBuf, PathBuf) {
    let pair = root_volume(s, t);
    if packed {
        return pair;
    }
    let job = t.0.join("portable.job");
    first_job(&pair.0, &job);
    let result = t.0.join("portable.result");
    solve_job(
        &job,
        None,
        &result,
        JobSolveOptions {
            work: work(),
            reader: reader(),
            ..Default::default()
        },
    )
    .unwrap();
    (job, result)
}
fn retire_pair(
    s: &ShardedPositionStore,
    input: &Path,
    result: &Path,
    o: RetireOptions,
    packed: bool,
) -> shark_store::Result<RetireReport> {
    if packed {
        s.retire_bundle(input, result, o)
    } else {
        s.retire_job(input, result, o)
    }
}
fn ingest_pair(
    s: &ShardedPositionStore,
    input: &Path,
    result: &Path,
    o: MutableLimits,
    packed: bool,
) {
    if packed {
        s.ingest_bundle(input, result, o).unwrap();
    } else {
        s.ingest_job(input, result, o).unwrap();
    }
}

#[test]
fn native_retirement_requires_committed_receipts_and_resumes_after_each_unlink_and_epoch() {
    for packed in [false, true] {
        let t = Temp::new();
        let mut s = source(&t, Normalization::CapturePrefixes, 64);
        let (input, result) = root_pair(&s, &t, packed);
        assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
        let mut prepared = limits();
        prepared.apply_shards = 0;
        ingest_pair(&s, &input, &result, prepared, packed);
        assert!(s.status().unwrap().pending);
        assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
        assert!(input.exists() && result.exists() && !marker(&input).exists());
        let mut drain = limits();
        drain.work.work = 0;
        s.run(drain.clone()).unwrap();
        assert!(!s.status().unwrap().pending);
        // Task receipts do not stand in for a committed packed-volume cursor.
        let package = t.0.join("root-input");
        let list = std::fs::read_to_string(package.join("volumes.txt")).unwrap();
        let volume = package.join(list.trim());
        assert!(
            s.retire_bundle(&volume, t.0.join("root-result"), RetireOptions::default())
                .is_err()
        );
        if packed {
            assert!(s.ingest_bundle(&input, &result, drain).unwrap().complete);
        }
        let before = s.status().unwrap().source;
        let dry = retire_pair(
            &s,
            &input,
            &result,
            RetireOptions {
                dry_run: true,
                ..Default::default()
            },
            packed,
        )
        .unwrap();
        assert!(dry.dry_run && !dry.marker_saved && !dry.complete);
        assert_eq!(dry.remaining_files, 2);
        assert!(!marker(&input).exists());
        for bad in [
            RetireOptions {
                max_files: 3,
                ..Default::default()
            },
            RetireOptions {
                time: Some(Duration::ZERO),
                ..Default::default()
            },
            RetireOptions {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..Default::default()
            },
        ] {
            assert!(retire_pair(&s, &input, &result, bad, packed).is_err());
            assert!(input.exists() && result.exists() && !marker(&input).exists());
        }
        let zero = retire_pair(
            &s,
            &input,
            &result,
            RetireOptions {
                max_files: 0,
                ..Default::default()
            },
            packed,
        )
        .unwrap();
        assert!(zero.marker_saved && !zero.complete);
        assert_eq!(zero.stopped, Stop::IoBudget);
        let pristine = std::fs::read(marker(&input)).unwrap();
        let other = Temp::new();
        let unrelated = source(&other, Normalization::CapturePrefixes, 64);
        assert!(
            retire_pair(
                &unrelated,
                &input,
                &result,
                RetireOptions::default(),
                packed
            )
            .is_err()
        );
        for offset in [0, 16, 528, 632, pristine.len() - 1] {
            let mut bad = pristine.clone();
            bad[offset] ^= 0x80;
            std::fs::write(marker(&input), bad).unwrap();
            assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
            assert!(input.exists() && result.exists());
        }
        std::fs::write(marker(&input), pristine).unwrap();
        assert!(
            retire_pair(
                &s,
                &input,
                &t.0.join("wrong-result"),
                RetireOptions::default(),
                packed
            )
            .is_err()
        );
        drop(s);
        s = ShardedPositionStore::open(t.source(), open()).unwrap();
        let one = retire_pair(
            &s,
            &input,
            &result,
            RetireOptions {
                max_files: 1,
                ..Default::default()
            },
            packed,
        )
        .unwrap();
        assert!(one.marker_saved && !one.complete);
        assert_eq!(one.removed_files, 1);
        assert!(input.exists() && !result.exists());
        drop(s);
        s = ShardedPositionStore::open(t.source(), open()).unwrap();
        let last = retire_pair(&s, &input, &result, RetireOptions::default(), packed).unwrap();
        assert!(last.complete && last.marker_saved);
        assert_eq!(last.removed_files, 1);
        assert_eq!(one.removed_bytes + last.removed_bytes, dry.remaining_bytes);
        let replay = retire_pair(&s, &input, &result, RetireOptions::default(), packed).unwrap();
        assert!(replay.complete && replay.removed_files == 0 && replay.removed_bytes == 0);
        let after = s.status().unwrap().source;
        assert_eq!(
            (
                before.phase,
                before.states,
                before.solved,
                before.verified,
                before.transitions
            ),
            (
                after.phase,
                after.states,
                after.solved,
                after.verified,
                after.transitions
            )
        );
        assert!(s.probe(s.root_graph()).is_err());
        s.restart_solving(false).unwrap();
        // Both payloads are absent; a marker still cannot bypass the epoch.
        assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
        assert_eq!(
            s.run(limits()).unwrap().status.source.root_future_margin,
            Some(2)
        );
    }
}

#[test]
fn native_retirement_protects_source_paths_symlinks_and_replaced_survivors() {
    for packed in [false, true] {
        let t = Temp::new();
        let s = source(&t, Normalization::CapturePrefixes, 64);
        let (input, result) = root_pair(&s, &t, packed);
        ingest_pair(&s, &input, &result, limits(), packed);
        let protected_input = t.source().join("transport-input");
        let protected_result = t.source().join("transport-result");
        std::fs::copy(&input, &protected_input).unwrap();
        std::fs::copy(&result, &protected_result).unwrap();
        assert!(
            retire_pair(
                &s,
                &protected_input,
                &protected_result,
                RetireOptions::default(),
                packed
            )
            .is_err()
        );
        assert!(protected_input.exists() && protected_result.exists());
        assert!(!marker(&protected_input).exists());
        #[cfg(unix)]
        {
            let alias = t.0.join("source-alias");
            std::os::unix::fs::symlink(t.source(), &alias).unwrap();
            assert!(
                retire_pair(
                    &s,
                    &alias.join("transport-input"),
                    &result,
                    RetireOptions::default(),
                    packed
                )
                .is_err()
            );
            let kept = t.0.join("kept-input");
            std::fs::rename(&input, &kept).unwrap();
            std::os::unix::fs::symlink(&kept, &input).unwrap();
            assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
            std::fs::remove_file(&input).unwrap();
            std::fs::rename(&kept, &input).unwrap();
        }
        let held = t.0.join("held-input");
        std::fs::rename(&input, &held).unwrap();
        assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
        assert!(result.exists() && !marker(&input).exists());
        std::fs::rename(&held, &input).unwrap();
        let one = retire_pair(
            &s,
            &input,
            &result,
            RetireOptions {
                max_files: 1,
                ..Default::default()
            },
            packed,
        )
        .unwrap();
        assert_eq!(one.removed_files, 1);
        assert!(input.exists() && !result.exists());
        let bytes = std::fs::read(&input).unwrap();
        std::fs::remove_file(&input).unwrap();
        std::fs::write(&input, &bytes).unwrap();
        assert!(retire_pair(&s, &input, &result, RetireOptions::default(), packed).is_err());
        assert_eq!(std::fs::read(&input).unwrap(), bytes);
        assert_eq!(s.status().unwrap().source.solved, 1);
    }
}

#[test]
fn native_retired_packed_pipeline_keeps_every_small_value_and_action() {
    for (policy, hash) in [
        (Normalization::None, 64),
        (Normalization::CapturePrefixes, 0),
    ] {
        let t = Temp::new();
        let s = source(&t, policy, hash);
        pipeline_retiring(&s, &t, hash.min(1), true);
        check_all(&s);
        assert_eq!(s.status().unwrap().source.root_future_margin, Some(2));
    }
}
