use redb::ReadableTable;
use shark_engine::{BoardSize, topology::capture::Normalization};
use shark_store::{
    OpenLimits, Phase, PositionStore, Stop, WorkLimits,
    pack::{
        ExportOptions,
        sharded::{ShardExportOptions, ShardOpenLimits, ShardedPack},
    },
    positions::{
        PositionExportOptions,
        jobs::{JobExportOptions, JobSolveOptions, solve_job},
    },
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "r818-recovery-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("source.r818db")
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
fn open() -> OpenLimits {
    OpenLimits {
        cache_bytes: 1 << 20,
        ..Default::default()
    }
}
fn create(t: &Temp) -> PositionStore {
    PositionStore::create(
        t.db(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap()
}
fn rows(path: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
    use redb::ReadableMultimapTable;
    let mut builder = redb::Database::builder();
    builder.set_cache_size(1 << 20);
    let db = builder.open(path).unwrap();
    let tx = db.begin_read().unwrap();
    let table = tx
        .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
            "r818_position_states_v1",
        ))
        .unwrap();
    let mut out = Vec::new();
    for entry in table.iter().unwrap() {
        let (k, values) = entry.unwrap();
        for v in values {
            out.push((k.value().to_vec(), v.unwrap().value().to_vec()));
        }
    }
    out
}
fn change_meta(t: &Temp, key: u8, mutate: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let db = redb::Database::open(t.db()).unwrap();
    let tx = db.begin_write().unwrap();
    let saved;
    {
        let mut meta = tx
            .open_table(redb::TableDefinition::<u8, &[u8]>::new(
                "r818_position_meta_v1",
            ))
            .unwrap();
        saved = meta.get(key).unwrap().unwrap().value().to_vec();
        let mut next = saved.clone();
        mutate(&mut next);
        meta.insert(key, next.as_slice()).unwrap();
    }
    tx.commit().unwrap();
    saved
}
fn false_root(t: &Temp) {
    use redb::ReadableMultimapTable;
    let db = redb::Database::open(t.db()).unwrap();
    let tx = db.begin_write().unwrap();
    {
        let mut table = tx
            .open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
                "r818_position_states_v1",
            ))
            .unwrap();
        let (k, v) = {
            let (k, mut values) = table.iter().unwrap().next_back().unwrap().unwrap();
            (
                k.value().to_vec(),
                values.next().unwrap().unwrap().value().to_vec(),
            )
        };
        assert_eq!(*v.last().unwrap(), 2);
        let mut bad = v.clone();
        *bad.last_mut().unwrap() = 0;
        table.remove(k.as_slice(), v.as_slice()).unwrap();
        table.insert(k.as_slice(), bad.as_slice()).unwrap();
    }
    tx.commit().unwrap();
}
fn options() -> ShardExportOptions {
    ShardExportOptions {
        pack: ExportOptions {
            work: work(),
            ..Default::default()
        },
        partition_bits: 1,
        ..Default::default()
    }
}

#[test]
fn verified_frontier_recovery_reuses_census_and_only_recomputes_the_failed_suffix() {
    let t = Temp::new();
    let s = create(&t);
    s.run(work()).unwrap();
    drop(s);
    let correct = rows(&t.db());
    let s = PositionStore::open(t.db(), open()).unwrap();
    s.restart_verification().unwrap();
    drop(s);
    false_root(&t);
    let mut s = PositionStore::open(t.db(), open()).unwrap();
    assert!(
        s.run(WorkLimits {
            batch_states: 1,
            ..work()
        })
        .is_err()
    );
    let failed = s.status().unwrap();
    assert_eq!(failed.phase, Phase::Verify);
    assert_eq!(failed.verified, 93);
    let reset = s.restart_solving(true).unwrap();
    assert_eq!(reset.solve_epoch, 1);
    assert!(reset.recomputing);
    assert_eq!(reset.reused_verified_prefix, 93);
    assert_eq!(reset.solved, 93);
    assert_eq!(reset.expanded, 94);
    assert_eq!(reset.verified, 0);
    assert!(s.probe(s.root_graph()).is_err());
    let solved = s
        .run(WorkLimits {
            work: 1,
            batch_states: 1,
            ..work()
        })
        .unwrap();
    assert_eq!(solved.status.phase, Phase::Verify);
    assert_eq!(solved.status.verified, 93);
    assert!(!solved.status.recomputing);
    assert_eq!(solved.committed_work, 1);
    drop(s);
    let mut s = PositionStore::open(t.db(), open()).unwrap();
    assert_eq!(s.format_version(), 2);
    let verified = s
        .run(WorkLimits {
            work: 1,
            batch_states: 1,
            ..work()
        })
        .unwrap();
    assert_eq!(verified.work, 1);
    assert_eq!(verified.stopped, Stop::Complete);
    assert_eq!(verified.status.root_future_margin, Some(2));
    assert_eq!(verified.status.verified, 94);
    assert_eq!(verified.status.expanded, 94);
    assert!(s.restart_solving(true).is_err());
    assert_eq!(s.status().unwrap().solve_epoch, 1);
    s.restart_verification().unwrap();
    let audit = s.run(work()).unwrap();
    assert_eq!(audit.work, 94);
    assert_eq!(audit.status.reused_verified_prefix, 0);
    drop(s);
    assert_eq!(rows(&t.db()), correct);
}

#[test]
fn source_epochs_reject_old_receipts_and_accept_new_worker_outputs_after_reopen() {
    let t = Temp::new();
    let mut s = create(&t);
    s.census(work()).unwrap();
    let package = t.0.join("legacy");
    let j = JobExportOptions {
        work: work(),
        partition_bits: 1,
        ..Default::default()
    };
    s.export_jobs(&package, j.clone()).unwrap();
    let first = std::fs::read_to_string(package.join("jobs.txt")).unwrap();
    let old_job = package.join(first.trim());
    let old_result = t.0.join("old-result");
    solve_job(
        &old_job,
        None,
        &old_result,
        JobSolveOptions {
            work: work(),
            ..Default::default()
        },
    )
    .unwrap();
    s.ingest_job(&old_job, &old_result, work()).unwrap();
    s.run(work()).unwrap();
    let old_catalog = t.0.join("old.r818gs");
    s.export_shards(&old_catalog, options()).unwrap();
    let snapshot = ShardedPack::open(
        &old_catalog,
        ShardOpenLimits {
            cache_bytes: 1 << 20,
            ..Default::default()
        },
    )
    .unwrap();
    let initial = s.status().unwrap();
    let reset = s.restart_solving(false).unwrap();
    assert_eq!(reset.solve_epoch, 1);
    assert_eq!(reset.solved, 0);
    assert_eq!(reset.states, initial.states);
    assert_eq!(reset.expanded, initial.expanded);
    assert_eq!(reset.solved_prefix_edges, None);
    assert!(
        s.ingest_job(&old_job, &old_result, work())
            .unwrap_err()
            .to_string()
            .contains("epoch")
    );
    assert!(s.probe(s.root_graph()).is_err());
    assert_eq!(snapshot.info().unwrap().root_future_margin, Some(2));
    drop(s);
    let s = PositionStore::create(
        t.db(),
        BoardSize::new(2).unwrap(),
        0,
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    assert_eq!(s.format_version(), 2);
    let package = t.0.join("fresh");
    assert_eq!(s.export_jobs(&package, j.clone()).unwrap().solve_epoch, 1);
    let next = std::fs::read_to_string(package.join("jobs.txt")).unwrap();
    let job = package.join(next.trim());
    let bytes = std::fs::read(&job).unwrap();
    assert_eq!(&bytes[..8], b"R818WJ02");
    assert_eq!(&bytes[16..24], b"R818PX02");
    assert_eq!(u64::from_le_bytes(bytes[248..256].try_into().unwrap()), 1);
    let result = t.0.join("fresh-result");
    let r = solve_job(
        &job,
        None,
        &result,
        JobSolveOptions {
            work: work(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r.solve_epoch, 1);
    assert_eq!(&std::fs::read(&result).unwrap()[..8], b"R818WR02");
    assert!(s.ingest_job(&job, &result, work()).unwrap().complete());
    assert_eq!(s.status().unwrap().solved, 1);
    assert!(s.ingest_job(&job, &result, work()).unwrap().complete());
    let package = t.0.join("fresh-next");
    s.export_jobs(
        &package,
        JobExportOptions {
            partition_bits: 0,
            ..j
        },
    )
    .unwrap();
    let next = std::fs::read_to_string(package.join("jobs.txt")).unwrap();
    let next_job = package.join(next.trim());
    let next_result = t.0.join("fresh-next-result");
    let solved = solve_job(
        &next_job,
        Some(&old_catalog),
        &next_result,
        JobSolveOptions {
            work: work(),
            reuse_snapshot: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(solved.states, 2);
    let partial = s
        .ingest_job(
            &next_job,
            &next_result,
            WorkLimits {
                work: 1,
                batch_states: 1,
                ..work()
            },
        )
        .unwrap();
    assert!(!partial.complete());
    assert_eq!(partial.position, 1);
    drop(s);
    let mut s = PositionStore::open(t.db(), open()).unwrap();
    let resumed = s.ingest_job(&next_job, &next_result, work()).unwrap();
    assert!(resumed.complete());
    assert_eq!(resumed.prior_applied, 1);
    assert_eq!(resumed.applied, 1);
    assert_eq!(
        s.ingest_job(&next_job, &next_result, work())
            .unwrap()
            .applied,
        0
    );
    assert_eq!(s.run(work()).unwrap().status.root_future_margin, Some(2));
    assert_eq!(s.ingest_job(&job, &result, work()).unwrap().applied, 0);
    assert_eq!(s.restart_solving(false).unwrap().solve_epoch, 2);
    assert!(s.ingest_job(&job, &result, work()).is_err());
    assert!(s.ingest_job(&next_job, &next_result, work()).is_err());
    assert!(s.ingest_job(&old_job, &old_result, work()).is_err());
    assert_eq!(s.status().unwrap().solved, 0);
    s.run(work()).unwrap();
    assert_eq!(snapshot.verify(work()).unwrap().states, 94);
}

#[test]
fn stale_scores_cannot_be_published_and_invalid_epoch_metadata_is_rejected() {
    let t = Temp::new();
    let mut s = create(&t);
    s.run(work()).unwrap();
    let catalog = t.0.join("prefix.r818gs");
    let mut o = options();
    o.pack.max_remaining = Some(2);
    s.export_shards(&catalog, o.clone()).unwrap();
    let original = std::fs::read(&catalog).unwrap();
    s.restart_solving(false).unwrap();
    assert!(s.extend_shards(&catalog, o.clone()).is_err());
    let pack = t.0.join("stale.r818gp");
    let p = PositionExportOptions {
        pack: ExportOptions {
            work: work(),
            max_remaining: Some(0),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(s.export_pack(&pack, p.clone()).is_err());
    s.run(WorkLimits {
        work: 1,
        batch_states: 1,
        ..work()
    })
    .unwrap();
    assert_eq!(s.status().unwrap().solved_prefix_edges, Some(1));
    assert!(s.extend_shards(&catalog, o).is_err());
    assert_eq!(std::fs::read(&catalog).unwrap(), original);
    assert_eq!(s.export_pack(&pack, p).unwrap().pack.states, 1);
    drop(s);
    for offset in [0, 16, 17, 18, 24, 32, 81, 95] {
        let saved = change_meta(&t, 2, |b| b[offset] ^= 0x80);
        assert!(
            PositionStore::open(t.db(), open()).is_err(),
            "accepted metadata {offset}"
        );
        change_meta(&t, 2, |b| *b = saved);
    }
    let saved = change_meta(&t, 2, |b| b[8..16].fill(0));
    assert!(PositionStore::open(t.db(), open()).is_err());
    change_meta(&t, 2, |b| *b = saved);
    let saved = change_meta(&t, 0, |b| b[..8].copy_from_slice(b"R818PX01"));
    assert!(PositionStore::open(t.db(), open()).is_err());
    change_meta(&t, 0, |b| *b = saved);
    let s = PositionStore::open(t.db(), open()).unwrap();
    assert_eq!(s.run(work()).unwrap().status.root_future_margin, Some(2));
}

#[test]
fn recomputation_is_unavailable_before_census_and_handles_a_tiny_five_board_tail() {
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
    let mut s = PositionStore::create(
        t.db(),
        size,
        size.edge_mask() ^ remaining,
        Normalization::CapturePrefixes,
        open(),
    )
    .unwrap();
    assert!(s.restart_solving(false).is_err());
    assert_eq!(s.format_version(), 1);
    assert_eq!(s.status().unwrap().solve_epoch, 0);
    assert_eq!(s.run(work()).unwrap().status.states, 1);
    s.restart_solving(false).unwrap();
    let r = s
        .run(WorkLimits {
            work: 2,
            batch_states: 1,
            ..work()
        })
        .unwrap();
    assert_eq!(r.work, 2);
    assert_eq!(r.status.expanded, 1);
    assert_eq!(r.status.root_future_margin, Some(25));
    assert_eq!(r.status.solve_epoch, 1);
}
