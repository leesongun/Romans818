use shark_engine::{
    BoardSize, Player, Position,
    topology::{Graph, capture::Normalization},
};
use shark_store::{
    MutableLimits, MutableOpenLimits, Phase, ShardedPositionStore, Stop, WorkLimits,
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "r818-mutable-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn root(&self) -> PathBuf {
        self.0.join("index")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn open() -> MutableOpenLimits {
    MutableOpenLimits {
        cache_bytes: 2 << 20,
        open_shards: 1,
        shard_file_bytes: 16 << 20,
        control_file_bytes: 64 << 20,
        ..Default::default()
    }
}
fn work() -> MutableLimits {
    MutableLimits {
        work: WorkLimits {
            time: None,
            work: 10000,
            states: 10000,
            transitions: 500000,
            batch_states: 16,
            ..Default::default()
        },
        apply_shards: 10000,
        ..Default::default()
    }
}
fn absolute(p: Position, memo: &mut std::collections::HashMap<(u64, u8, Player), i16>) -> i16 {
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
fn check_all(s: &ShardedPositionStore) {
    let size = BoardSize::new(2).unwrap();
    let mut memo = std::collections::HashMap::new();
    for drawn in 0..=size.edge_mask() {
        let mut p = Position::new(size);
        for mv in p.legal_moves().collect::<Vec<_>>() {
            if drawn & (1 << mv.index(size).unwrap()) != 0 {
                p.play(mv).unwrap();
            }
        }
        let complete = p.completed_boxes();
        for scores0 in [0, complete] {
            for player in [Player::Zero, Player::One] {
                let p = Position::from_parts(size, drawn, [scores0, complete - scores0], player)
                    .unwrap();
                let expected = absolute(p, &mut memo);
                let probe = s.probe(Graph::from_position(p)).unwrap().unwrap();
                let projected = p.margin()
                    + if player == Player::Zero {
                        probe.value
                    } else {
                        -probe.value
                    };
                assert_eq!(projected, expected, "mask {drawn:x}");
                if let Some(action) = probe.best {
                    let mut child = p;
                    child
                        .play(shark_engine::topology::physical_action(p, action).unwrap())
                        .unwrap();
                    assert_eq!(absolute(child, &mut memo), expected);
                }
            }
        }
    }
}

#[test]
fn native_mutable_shards_complete_small_proofs_with_one_open_file() {
    for (policy, hash, bits, count) in [
        (Normalization::None, 64, 1, 192),
        (Normalization::CapturePrefixes, 0, 0, 94),
    ] {
        let t = Temp::new();
        let s = ShardedPositionStore::create_with_hash_bits(
            t.root(),
            BoardSize::new(2).unwrap(),
            0,
            policy,
            bits,
            hash,
            open(),
        )
        .unwrap();
        if hash == 0 {
            let mut small = work();
            small.shard_rows = 1;
            let r = s.census(small).unwrap();
            assert_eq!(r.stopped, Stop::ShardBudget);
            assert_eq!(r.status.source.states, 1);
            assert_eq!(r.status.source.expanded, 0);
        }
        let r = s.run(work()).unwrap();
        assert_eq!(r.stopped, Stop::Complete);
        assert_eq!(r.status.source.states, count);
        assert_eq!(r.status.source.root_future_margin, Some(2));
        assert!(r.status.shards > 1);
        assert!(r.status.peak_open_shards <= 1);
        drop(s);
        let s = ShardedPositionStore::open(
            t.root(),
            MutableOpenLimits {
                cache_bytes: 33 << 20,
                open_shards: 32,
                ..open()
            },
        )
        .unwrap();
        assert_eq!(s.probe(s.root_graph()).unwrap().unwrap().value, 2);
        check_all(&s);
    }
}
#[test]
fn a_cross_file_batch_fences_exact_reads_and_resumes_after_each_shard() {
    let t = Temp::new();
    let s = ShardedPositionStore::create(
        t.root(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        8,
        open(),
    )
    .unwrap();
    let mut limits = work();
    limits.apply_shards = 0;
    let r = s.run(limits).unwrap();
    assert!(r.status.pending);
    assert_eq!(r.stopped, Stop::IoBudget);
    assert_eq!(r.status.source.states, 1);
    assert_eq!(r.status.source.expanded, 0);
    assert!(r.status.pending_targets > 1);
    assert!(s.probe(s.root_graph()).is_err());
    for timed in [true, false] {
        let mut limit = work();
        if timed {
            limit.work.time = Some(std::time::Duration::ZERO)
        } else {
            limit.work.cancel = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                true,
            )))
        }
        let stopped = s.run(limit).unwrap();
        assert!(stopped.status.pending);
        assert_eq!(stopped.status.source.expanded, 0);
    }
    let mut prior = r.status.pending_targets;
    drop(s);
    loop {
        let s = ShardedPositionStore::open(t.root(), open()).unwrap();
        let mut limits = work();
        limits.work.work = 0;
        limits.apply_shards = 1;
        let r = s.run(limits).unwrap();
        assert!(r.applied_shards <= 1);
        if !r.status.pending {
            assert!(r.status.source.states > 1);
            assert_eq!(r.status.source.expanded, 1);
            break;
        }
        assert_eq!(r.status.source.states, 1);
        assert_eq!(r.status.source.expanded, 0);
        assert!(s.probe(s.root_graph()).is_err());
        assert!(prior > 0);
        prior -= 1;
    }
    let s = ShardedPositionStore::open(t.root(), open()).unwrap();
    assert_eq!(s.run(work()).unwrap().status.source.phase, Phase::Complete);
    assert_eq!(
        s.probe(Graph::from_drawn(BoardSize::new(2).unwrap(), 0).unwrap())
            .unwrap()
            .unwrap()
            .value,
        2
    );
}

#[test]
fn redo_rejects_a_forged_ack_cursor_and_replays_a_committed_unacknowledged_shard() {
    use redb::{ReadableTable, ReadableTableMetadata};
    const META: redb::TableDefinition<u8, &[u8]> =
        redb::TableDefinition::new("r818_mutable_meta_v1");
    const TARGETS: redb::TableDefinition<&[u8], &[u8]> =
        redb::TableDefinition::new("r818_mutable_targets_v1");
    const ACKS: redb::TableDefinition<&[u8], &[u8]> =
        redb::TableDefinition::new("r818_mutable_acks_v1");
    let t = Temp::new();
    let s = ShardedPositionStore::create(
        t.root(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        8,
        open(),
    )
    .unwrap();
    let mut limit = work();
    limit.apply_shards = 0;
    assert!(s.run(limit).unwrap().status.pending);
    drop(s);
    let control = t.root().join("control.r818db");
    let original = {
        let db = redb::Database::open(&control).unwrap();
        let tx = db.begin_write().unwrap();
        let original;
        {
            let targets = tx.open_table(TARGETS).unwrap();
            let last = targets
                .iter()
                .unwrap()
                .next_back()
                .unwrap()
                .unwrap()
                .0
                .value()
                .to_vec();
            let mut meta = tx.open_table(META).unwrap();
            original = meta.get(4).unwrap().unwrap().value().to_vec();
            let mut forged = original.clone();
            forged[40] = 1;
            forged[41..44].copy_from_slice(&last);
            let crc = shark_engine::checksum::update(0, &forged[..242]);
            forged[242..].copy_from_slice(&crc.to_le_bytes());
            meta.insert(4, forged.as_slice()).unwrap();
        }
        tx.commit().unwrap();
        original
    };
    let s = ShardedPositionStore::open(t.root(), open()).unwrap();
    let mut limit = work();
    limit.work.work = 0;
    assert!(s.run(limit.clone()).is_err());
    assert_eq!(s.status().unwrap().source.expanded, 0);
    drop(s);
    {
        let db = redb::Database::open(&control).unwrap();
        let tx = db.begin_write().unwrap();
        {
            tx.open_table(META)
                .unwrap()
                .insert(4, original.as_slice())
                .unwrap();
        }
        tx.commit().unwrap();
    }
    let s = ShardedPositionStore::open(t.root(), open()).unwrap();
    limit.apply_shards = 1;
    let part = s.run(limit.clone()).unwrap();
    assert!(part.status.pending);
    assert_eq!(part.applied_shards, 1);
    drop(s);
    // This is the exact durable state of a crash after a shard commit but
    // before its control acknowledgement: shard data new, control still old.
    {
        let db = redb::Database::open(&control).unwrap();
        let tx = db.begin_write().unwrap();
        {
            tx.open_table(META)
                .unwrap()
                .insert(4, original.as_slice())
                .unwrap();
            let mut acks = tx.open_table(ACKS).unwrap();
            assert_eq!(acks.len().unwrap(), 1);
            let key = acks
                .iter()
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .0
                .value()
                .to_vec();
            acks.remove(key.as_slice()).unwrap();
        }
        tx.commit().unwrap();
    }
    let s = ShardedPositionStore::open(t.root(), open()).unwrap();
    limit.apply_shards = 10000;
    let r = s.run(limit).unwrap();
    assert!(!r.status.pending);
    assert_eq!(r.status.source.expanded, 1);
    assert_eq!(
        s.run(work()).unwrap().status.source.root_future_margin,
        Some(2)
    );
}

#[test]
fn damaged_unapplied_payload_preserves_the_source_checkpoint_and_can_be_restored() {
    use redb::ReadableTable;
    const WRITES: redb::TableDefinition<&[u8], &[u8]> =
        redb::TableDefinition::new("r818_mutable_writes_v1");
    let t = Temp::new();
    let s = ShardedPositionStore::create(
        t.root(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        2,
        open(),
    )
    .unwrap();
    let mut limit = work();
    limit.apply_shards = 0;
    let r = s.run(limit).unwrap();
    assert!(r.status.pending);
    drop(s);
    let control = t.root().join("control.r818db");
    let (key, original) = {
        let db = redb::Database::open(&control).unwrap();
        let tx = db.begin_write().unwrap();
        let pair;
        {
            let mut writes = tx.open_table(WRITES).unwrap();
            pair = {
                let (k, v) = writes.iter().unwrap().next().unwrap().unwrap();
                (k.value().to_vec(), v.value().to_vec())
            };
            let mut bad = pair.1.clone();
            bad[2] = 0;
            writes.insert(pair.0.as_slice(), bad.as_slice()).unwrap();
        }
        tx.commit().unwrap();
        pair
    };
    let s = ShardedPositionStore::open(t.root(), open()).unwrap();
    assert!(s.run(work()).is_err());
    let r = s.status().unwrap();
    assert!(r.pending);
    assert_eq!(r.source.states, 1);
    assert_eq!(r.source.expanded, 0);
    assert!(s.probe(s.root_graph()).is_err());
    drop(s);
    {
        let db = redb::Database::open(&control).unwrap();
        let tx = db.begin_write().unwrap();
        {
            tx.open_table(WRITES)
                .unwrap()
                .insert(key.as_slice(), original.as_slice())
                .unwrap();
        }
        tx.commit().unwrap();
    }
    let s = ShardedPositionStore::open(t.root(), open()).unwrap();
    assert_eq!(
        s.run(work()).unwrap().status.source.root_future_margin,
        Some(2)
    );
}

#[test]
fn a_false_score_cannot_finish_verification_and_recovery_retains_the_verified_prefix() {
    use redb::ReadableTable;
    const ROWS: redb::TableDefinition<&[u8], u8> =
        redb::TableDefinition::new("r818_mutable_rows_v1");
    let t = Temp::new();
    let s = ShardedPositionStore::create(
        t.root(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        1,
        open(),
    )
    .unwrap();
    let c = s.census(work()).unwrap();
    let count = c.status.source.states;
    let mut limit = work();
    limit.work.work = count;
    s.run(limit).unwrap();
    let mut drain = work();
    drain.work.work = 0;
    let status = s.run(drain).unwrap().status;
    assert_eq!(status.source.phase, Phase::Verify);
    assert_eq!(status.source.verified, 0);
    drop(s);
    let file = std::fs::read_dir(t.root().join("parts/0c"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "r818ms"))
        .unwrap();
    {
        let db = redb::Database::open(file).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut rows = tx.open_table(ROWS).unwrap();
            let key = {
                let (k, v) = rows.iter().unwrap().next().unwrap().unwrap();
                assert_eq!(v.value(), 2);
                k.value().to_vec()
            };
            rows.insert(key.as_slice(), 0).unwrap();
        }
        tx.commit().unwrap();
    }
    let mut s = ShardedPositionStore::open(t.root(), open()).unwrap();
    assert!(s.run(work()).is_err());
    assert!(s.probe(s.root_graph()).is_err());
    let verified = s.status().unwrap().source.verified;
    assert!(verified > 0 && verified < count);
    let restart = s.restart_solving(true).unwrap();
    assert_eq!(restart.source.reused_verified_prefix, verified);
    assert_eq!(restart.source.solve_epoch, 1);
    let r = s.run(work()).unwrap();
    assert_eq!(r.work, 2 * (count - verified));
    assert_eq!(r.status.source.root_future_margin, Some(2));
}

#[test]
fn tiny_five_board_tails_and_wrong_source_shards_are_checked() {
    let t = Temp::new();
    let size = BoardSize::FIVE;
    let remaining = 0b1111u64;
    let s = ShardedPositionStore::create(
        t.root(),
        size,
        size.edge_mask() ^ remaining,
        Normalization::None,
        1,
        open(),
    )
    .unwrap();
    assert_eq!(s.run(work()).unwrap().stopped, Stop::Complete);
    let mut memo = std::collections::HashMap::new();
    for tail in 0..=remaining {
        let drawn = size.edge_mask() ^ remaining | tail;
        let mut p = Position::new(size);
        for mv in p.legal_moves().collect::<Vec<_>>() {
            if drawn & (1 << mv.index(size).unwrap()) != 0 {
                p.play(mv).unwrap();
            }
        }
        let value = absolute(p, &mut memo);
        let probe = s.probe(Graph::from_position(p)).unwrap().unwrap();
        assert_eq!(
            p.margin()
                + if p.player() == Player::Zero {
                    probe.value
                } else {
                    -probe.value
                },
            value
        );
    }
    drop(s);
    let other = Temp::new();
    let b = ShardedPositionStore::create(
        other.root(),
        size,
        size.edge_mask() ^ remaining,
        Normalization::None,
        1,
        open(),
    )
    .unwrap();
    drop(b);
    let part = |root: PathBuf| {
        let dir = std::fs::read_dir(root.join("parts/04")).unwrap();
        dir.map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "r818ms"))
            .unwrap()
    };
    let destination = part(t.root());
    let foreign = part(other.root());
    std::fs::copy(foreign, destination).unwrap();
    assert!(ShardedPositionStore::open(t.root(), open()).is_err());
}
