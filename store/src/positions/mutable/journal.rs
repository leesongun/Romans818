use super::*;
use shark_engine::checksum;
use std::ops::Bound::{Excluded, Unbounded};

pub(super) type Changes = BTreeMap<Part, BTreeMap<Vec<u8>, Change>>;
impl ShardedPositionStore {
    pub(super) fn prepare(
        &self,
        before: &Progress,
        after: &Progress,
        changes: Changes,
        limit: u64,
    ) -> Result<()> {
        self.prepare_receipt(before, after, changes, limit, None)
    }
    pub(super) fn prepare_receipt(
        &self,
        before: &Progress,
        after: &Progress,
        changes: Changes,
        limit: u64,
        receipt: Option<jobs::ReceiptStep>,
    ) -> Result<()> {
        if changes.is_empty() {
            if receipt.is_some() {
                return Err("worker receipt has no source writes".into());
            }
            self.save_progress(before, after)?;
            return Ok(());
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        let mut meta = tx.open_table(META)?;
        if meta.get(4)?.is_some()
            || meta.get(6)?.is_some()
            || meta.get(1)?.ok_or("missing mutable checkpoint")?.value() != before.encode()
        {
            return Err("mutable checkpoint changed before journal preparation".into());
        }
        let seq = u64::from_le_bytes(
            meta.get(5)?
                .ok_or("missing mutable sequence")?
                .value()
                .try_into()?,
        )
        .checked_add(1)
        .ok_or("mutable sequence overflow")?;
        let mut target_table = tx.open_table(TARGETS)?;
        let mut writes = tx.open_table(WRITES)?;
        if target_table.len()? != 0 || writes.len()? != 0 || tx.open_table(ACKS)?.len()? != 0 {
            return Err("unowned mutable journal rows".into());
        }
        let parts = tx.open_table(PARTS)?;
        let (mut targets, mut count, mut bytes) = (
            0u64,
            0u64,
            250u64
                + if receipt.is_some() {
                    8 + jobs::ReceiptStep::BYTES as u64
                } else {
                    0
                },
        );
        for (part, rows) in changes {
            let target_writes = rows.len() as u64;
            let old = parts
                .get(part.as_slice())?
                .map(|v| Stats::decode(v.value()))
                .transpose()?;
            let mut crc = seed(&self.layout, seq, part);
            let mut final_rows = old.unwrap_or_default().rows;
            for (ordinal, (_, change)) in rows.into_iter().enumerate() {
                let b = change.encode();
                let key = write_key(part, ordinal as u64);
                crc = checksum::update(checksum::update(crc, &(ordinal as u64).to_le_bytes()), &b);
                if change.before.is_none() {
                    final_rows = final_rows
                        .checked_add(1)
                        .ok_or("mutable row count overflow")?;
                }
                writes.insert(key.as_slice(), b.as_slice())?;
                bytes = bytes
                    .checked_add(11 + b.len() as u64)
                    .ok_or("mutable journal size overflow")?;
                count += 1;
            }
            let t = Target {
                before: old,
                rows: final_rows,
                writes: target_writes,
                crc,
            };
            target_table.insert(part.as_slice(), t.encode().as_slice())?;
            targets += 1;
            bytes += 79;
            if bytes > limit || bytes > MAX_JOURNAL {
                return Err("mutable journal byte cap exceeded before publication".into());
            }
        }
        let mut p = Pending {
            sequence: seq,
            before: before.clone(),
            after: after.clone(),
            targets,
            writes: count,
            bytes,
            last: None,
            receipt: None,
        };
        if let Some(step) = receipt {
            step.validate(self, &p, &Epoch::read(&meta)?)?;
            step.check_before(&tx)?;
            let b = step.encode(&self.layout, &p)?;
            p.receipt = Some(u64::from_le_bytes(b[b.len() - 8..].try_into()?));
            meta.insert(6, b.as_slice())?;
        }
        meta.insert(4, p.encode().as_slice())?;
        meta.insert(5, seq.to_le_bytes().as_slice())?;
        drop(parts);
        drop(writes);
        drop(target_table);
        drop(meta);
        tx.commit()?;
        Ok(())
    }
    pub(super) fn save_progress(&self, before: &Progress, after: &Progress) -> Result<()> {
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        {
            let mut m = tx.open_table(META)?;
            if m.get(4)?.is_some()
                || m.get(6)?.is_some()
                || m.get(1)?.ok_or("missing mutable checkpoint")?.value() != before.encode()
            {
                return Err("mutable progress compare failed".into());
            }
            let mut epoch = Epoch::read(&m)?;
            epoch.validate(&self.config, before)?;
            if before.phase == Phase::Solve && after.phase == Phase::Verify {
                let mut check = after.clone();
                epoch.begin_verify(&mut check);
                if check.encode() != after.encode() {
                    return Err("mutable verification prefix mismatch".into());
                }
                epoch.store(&mut m)?;
            }
            m.insert(1, after.encode().as_slice())?;
        }
        tx.commit()?;
        Ok(())
    }
    pub(super) fn apply(
        &self,
        control: &mut Control<'_>,
        cap: u64,
        applied: &mut u64,
    ) -> Result<Option<u64>> {
        let (_, _, pending) = self.metadata()?;
        let Some(mut pending) = pending else {
            return Ok(Some(0));
        };
        {
            let source = self.db.begin_read()?;
            if source.open_table(TARGETS)?.len()? != pending.targets
                || source.open_table(WRITES)?.len()? != pending.writes
            {
                return Err("mutable journal lost target/change rows".into());
            }
        }
        loop {
            // Do not pin an old control snapshot across acknowledgement commits.
            let target: Option<(Part, Target)> = {
                let source = self.db.begin_read()?;
                let targets = source.open_table(TARGETS)?;
                let mut range = if let Some(last) = pending.last {
                    targets.range::<&[u8]>((Excluded(last.as_slice()), Unbounded))?
                } else {
                    targets.range::<&[u8]>(..)?
                };
                range
                    .next()
                    .transpose()?
                    .map(|(k, v)| -> Result<_> {
                        Ok((k.value().try_into()?, Target::decode(v.value())?))
                    })
                    .transpose()?
            };
            let Some((part, t)) = target else { break };
            if !control.check() {
                return Ok(None);
            }
            if *applied >= cap {
                control.stopped = Some(Stop::IoBudget);
                return Ok(None);
            }
            let after = t.after(pending.sequence);
            let source = self.db.begin_read()?;
            let writes = source.open_table(WRITES)?;
            let complete = self.with_part(part, t.before.is_none(), |db| {
                let found = Self::shard_stats(db)?;
                if found == after {
                    return Ok(true);
                }
                if found != t.before.unwrap_or_default() {
                    return Err("mutable redo shard revision conflict".into());
                }
                let mut tx = db.begin_write()?;
                tx.set_durability(Durability::Immediate);
                {
                    let mut table = tx.open_table(ROWS)?;
                    let mut crc = seed(&self.layout, pending.sequence, part);
                    let mut added = 0;
                    for ordinal in 0..t.writes {
                        if !control.check() {
                            return Ok(false);
                        }
                        let key = write_key(part, ordinal);
                        let saved = writes
                            .get(key.as_slice())?
                            .ok_or("mutable redo change missing")?;
                        let b = saved.value();
                        let change = Change::decode(b)?;
                        crc = checksum::update(checksum::update(crc, &ordinal.to_le_bytes()), b);
                        let row = self
                            .layout
                            .row(&self.config, part, &change.key, change.after)?;
                        if row.value.is_none() && change.after != UNSOLVED {
                            return Err("invalid mutable redo score".into());
                        }
                        let old = table.get(change.key.as_slice())?.map(|v| v.value());
                        if old != change.before {
                            return Err("mutable redo before-image conflict".into());
                        }
                        table.insert(change.key.as_slice(), change.after)?;
                        added += u64::from(old.is_none());
                    }
                    if crc != t.crc
                        || found.rows.checked_add(added) != Some(t.rows)
                        || table.len()? != t.rows
                    {
                        return Err("mutable redo checksum/count mismatch".into());
                    }
                    tx.open_table(SHARD_META)?
                        .insert(1, after.encode().as_slice())?;
                }
                tx.commit()?;
                Ok(true)
            })?;
            drop(writes);
            drop(source);
            if !complete {
                return Ok(None);
            }
            backend::sync_dir(crate::pack::parent(&self.path(part)))?;
            pending.last = Some(part);
            let mut tx = self.db.begin_write()?;
            tx.set_durability(Durability::Immediate);
            {
                tx.open_table(ACKS)?
                    .insert(part.as_slice(), after.encode().as_slice())?;
                tx.open_table(META)?
                    .insert(4, pending.encode().as_slice())?;
            }
            tx.commit()?;
            *applied += 1;
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        {
            let mut meta = tx.open_table(META)?;
            let current = Pending::decode(
                meta.get(4)?
                    .ok_or("mutable redo checkpoint missing")?
                    .value(),
            )?;
            if current.encode() != pending.encode()
                || meta.get(1)?.ok_or("missing mutable checkpoint")?.value()
                    != pending.before.encode()
            {
                return Err("mutable redo completion binding mismatch".into());
            }
            let target_table = tx.open_table(TARGETS)?;
            let acks = tx.open_table(ACKS)?;
            if acks.len()? != pending.targets {
                return Err("mutable redo is missing shard acknowledgements".into());
            }
            let mut parts = tx.open_table(PARTS)?;
            for item in target_table.iter()? {
                let (k, v) = item?;
                let t = Target::decode(v.value())?;
                if acks
                    .get(k.value())?
                    .is_none_or(|v| v.value() != t.after(pending.sequence).encode())
                {
                    return Err("mutable shard acknowledgement binding mismatch".into());
                }
                let old = parts
                    .get(k.value())?
                    .map(|v| Stats::decode(v.value()))
                    .transpose()?;
                if old != t.before {
                    return Err("mutable catalog changed during redo".into());
                }
                parts.insert(k.value(), t.after(pending.sequence).encode().as_slice())?;
            }
            self.commit_receipt(&tx, &mut meta, &pending)?;
            if pending.before.phase == Phase::Solve && pending.after.phase == Phase::Verify {
                let mut epoch = Epoch::read(&meta)?;
                epoch.validate(&self.config, &pending.before)?;
                let mut after = pending.after.clone();
                epoch.begin_verify(&mut after);
                if after.encode() != pending.after.encode() {
                    return Err("worker verifier prefix mismatch".into());
                }
                epoch.store(&mut meta)?;
            }
            meta.insert(1, pending.after.encode().as_slice())?;
            meta.remove(4)?;
        }
        tx.delete_table(TARGETS)?;
        tx.delete_table(WRITES)?;
        tx.delete_table(ACKS)?;
        tx.commit()?;
        Ok(Some(match pending.before.phase {
            Phase::Census => pending.after.expanded - pending.before.expanded,
            Phase::Solve => pending.after.solved - pending.before.solved,
            Phase::Verify => pending.after.verified - pending.before.verified,
            Phase::Complete => 0,
        }))
    }
}
