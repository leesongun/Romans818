use super::*;

impl ShardedPositionStore {
    pub fn run(&self, limits: MutableLimits) -> Result<MutableReport> {
        self.advance(limits, false)
    }
    pub fn census(&self, limits: MutableLimits) -> Result<MutableReport> {
        self.advance(limits, true)
    }
    fn advance(&self, limits: MutableLimits, census_only: bool) -> Result<MutableReport> {
        if !(1..=4096).contains(&limits.work.batch_states)
            || !(250..=MAX_JOURNAL).contains(&limits.journal_bytes)
            || limits.shard_rows == 0
        {
            return Err("invalid mutable batch/journal/shard-row limits".into());
        }
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let started = Instant::now();
        let mut control = Control::new(&limits.work);
        let (mut applied, mut committed) = (0, 0);
        while control.check() {
            if self.metadata()?.2.is_some() {
                match self.apply(&mut control, limits.apply_shards, &mut applied)? {
                    Some(rows) => committed += rows,
                    None => break,
                }
            }
            let (before, epoch, _) = self.metadata()?;
            epoch.validate(&self.config, &before)?;
            if before.phase == Phase::Complete {
                break;
            }
            if census_only && before.phase != Phase::Census {
                control.stopped = Some(Stop::PhaseBoundary);
                break;
            }
            if before.states > limits.work.states {
                control.stopped = Some(Stop::StateBudget);
                break;
            }
            let Some(first) = self.next(&before)? else {
                let count = match before.phase {
                    Phase::Census => before.expanded,
                    Phase::Solve => before.solved,
                    Phase::Verify => before.verified,
                    Phase::Complete => unreachable!(),
                };
                if count != before.states {
                    return Err("mutable cursor skipped source rows".into());
                }
                let mut after = before.clone();
                after.phase = match before.phase {
                    Phase::Census => Phase::Solve,
                    Phase::Solve => Phase::Verify,
                    Phase::Verify => Phase::Complete,
                    Phase::Complete => unreachable!(),
                };
                after.cursor = None;
                if before.phase == Phase::Solve {
                    after.cursor = epoch.prefix_cursor;
                    after.verified = epoch.prefix_count;
                }
                self.save_progress(&before, &after)?;
                continue;
            };
            let (after, changes, staged) =
                self.plan(&before, &epoch, first, &limits, &mut control, started)?;
            if staged == 0 {
                break;
            }
            let no_changes = changes.is_empty();
            self.prepare(&before, &after, changes, limits.journal_bytes)?;
            if no_changes {
                committed += staged as u64;
            }
            // A completed prefix still commits when a later row met a quota.
            // Do not apply a newly prepared journal after time/cancellation.
            if control.stopped.is_some() {
                break;
            }
        }
        let status = self.status()?;
        let stopped = if status.source.phase == Phase::Complete && !status.pending {
            Stop::Complete
        } else {
            control.stopped.unwrap_or(Stop::WorkBudget)
        };
        Ok(MutableReport {
            status,
            stopped,
            work: control.work,
            transitions: control.transitions,
            applied_shards: applied,
            committed_source_rows: committed,
            elapsed: started.elapsed(),
        })
    }
    pub fn restart_verification(&self) -> Result<()> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| "mutable operation lock poisoned")?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        {
            let mut meta = tx.open_table(META)?;
            if meta.get(4)?.is_some() {
                return Err("finish mutable redo before restarting verification".into());
            }
            let mut p =
                Progress::decode(meta.get(1)?.ok_or("missing mutable checkpoint")?.value())?;
            let mut epoch = Epoch::read(&meta)?;
            epoch.validate(&self.config, &p)?;
            if ![Phase::Verify, Phase::Complete].contains(&p.phase) {
                return Err("mutable solving must finish before verification".into());
            }
            if p.phase == Phase::Complete {
                p.phase = Phase::Verify;
                p.cursor = None;
                p.verified = 0;
                epoch.prefix_count = 0;
                epoch.prefix_cursor = None;
            }
            meta.insert(1, p.encode().as_slice())?;
            epoch.store(&mut meta)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn restart_solving(&mut self, from_verified: bool) -> Result<MutableStatus> {
        self.require_clean()?;
        let mut config = self.config.clone();
        config.version = 2;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        {
            let mut meta = tx.open_table(META)?;
            let mut p =
                Progress::decode(meta.get(1)?.ok_or("missing mutable checkpoint")?.value())?;
            let old = Epoch::read(&meta)?;
            old.validate(&self.config, &p)?;
            if p.phase == Phase::Census || from_verified && p.phase != Phase::Verify {
                return Err(
                    "mutable recovery requires census completion / a verified prefix".into(),
                );
            }
            let mut epoch = Epoch {
                number: old
                    .number
                    .checked_add(1)
                    .ok_or("mutable solve epoch overflow")?,
                active: true,
                prefix_count: if from_verified { p.verified } else { 0 },
                prefix_cursor: if from_verified { p.cursor } else { None },
            };
            if epoch.prefix_count == 0 {
                epoch.prefix_cursor = None;
            }
            p.phase = Phase::Solve;
            p.solved = epoch.prefix_count;
            p.verified = 0;
            p.cursor = epoch.prefix_cursor;
            if p.solved == p.states {
                epoch.begin_verify(&mut p);
            }
            epoch.validate(&config, &p)?;
            meta.insert(0, config.encode().as_slice())?;
            meta.insert(1, p.encode().as_slice())?;
            epoch.store(&mut meta)?;
        }
        tx.commit()?;
        self.config = config;
        self.status()
    }
}
