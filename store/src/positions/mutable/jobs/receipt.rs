use super::*;
use crate::positions::jobs::{
    codec::{HEADER, Header, Kind},
    ingest::Receipt,
};
use shark_engine::checksum;

pub(super) const RECEIPTS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("r818_mutable_jobs_v1");
pub(super) const STEP_BYTES: usize = 1156;

pub(in crate::positions::mutable) struct ReceiptStep {
    pub key: Vec<u8>,
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
}
fn digest(layout: &Layout, p: &Pending, bytes: &[u8]) -> u64 {
    let mut crc = checksum::update(0, &layout.encode());
    crc = checksum::update(crc, &p.sequence.to_le_bytes());
    crc = checksum::update(crc, &p.before.encode());
    crc = checksum::update(crc, &p.after.encode());
    checksum::update(crc, bytes)
}
fn header(bytes: [u8; HEADER], branches: u64) -> Result<Header> {
    let c = Identity::decode(&bytes[16..168])?;
    let width = match &bytes[..8] {
        b"R818WJ01" | b"R818WJ02" => c.width(bytes[184]),
        b"R818WR01" | b"R818WR02" => 1,
        _ => return Err("invalid receipt job/result header".into()),
    };
    let states = u64::from_le_bytes(bytes[192..200].try_into()?);
    let length = states
        .checked_mul(width as u64)
        .and_then(|n| n.checked_add(HEADER as u64))
        .ok_or("receipt frame length overflow")?;
    Header::decode(bytes, length, branches)
}
impl ReceiptStep {
    pub const BYTES: usize = STEP_BYTES;
    pub fn check_before(&self, tx: &redb::WriteTransaction) -> Result<()> {
        let table = tx.open_table(RECEIPTS)?;
        if table.get(self.key.as_slice())?.map(|v| v.value().to_vec()) != self.before {
            return Err("mutable receipt before image changed".into());
        }
        Ok(())
    }
    pub fn encode(&self, layout: &Layout, p: &Pending) -> Result<Vec<u8>> {
        if ![28, 36].contains(&self.key.len())
            || self.after.len() != 544
            || self.before.as_ref().is_some_and(|b| b.len() != 544)
        {
            return Err("invalid mutable receipt step width".into());
        }
        let mut b = vec![0; STEP_BYTES];
        b[..8].copy_from_slice(b"R818MR01");
        b[8..16].copy_from_slice(&p.sequence.to_le_bytes());
        b[16] = self.key.len() as u8;
        b[17] = u8::from(self.before.is_some());
        if let Some(old) = &self.before {
            b[24..568].copy_from_slice(old);
        }
        b[568..1112].copy_from_slice(&self.after);
        b[1112..1112 + self.key.len()].copy_from_slice(&self.key);
        let crc = digest(layout, p, &b[..1148]);
        b[1148..].copy_from_slice(&crc.to_le_bytes());
        Ok(b)
    }
    pub fn decode(layout: &Layout, p: &Pending, b: &[u8]) -> Result<Self> {
        if b.len() != STEP_BYTES
            || &b[..8] != b"R818MR01"
            || ![28, 36].contains(&b[16])
            || b[17] > 1
            || b[18..24].iter().any(|v| *v != 0)
            || b[1112 + usize::from(b[16])..1148].iter().any(|v| *v != 0)
            || b[17] == 0 && b[24..568].iter().any(|v| *v != 0)
            || u64::from_le_bytes(b[8..16].try_into()?) != p.sequence
            || Some(u64::from_le_bytes(b[1148..].try_into()?)) != p.receipt
            || digest(layout, p, &b[..1148]) != p.receipt.ok_or("missing receipt journal link")?
        {
            return Err("invalid mutable receipt step or journal binding".into());
        }
        Ok(Self {
            key: b[1112..1112 + usize::from(b[16])].to_vec(),
            before: (b[17] == 1).then(|| b[24..568].to_vec()),
            after: b[568..1112].to_vec(),
        })
    }
    pub fn validate(
        &self,
        source: &ShardedPositionStore,
        p: &Pending,
        epoch: &Epoch,
    ) -> Result<()> {
        if self.after.len() != 544 {
            return Err("invalid mutable receipt payload".into());
        }
        let job = header(self.after[..256].try_into()?, source.config.graph.branches)?;
        let result = header(
            self.after[256..512].try_into()?,
            source.config.graph.branches,
        )?;
        epoch.require(&source.config, &p.before, job.epoch)?;
        if job.kind != Kind::Job
            || job.config != source.config
            || !result.matches_job(&job)
            || self.key != job.receipt_key()
        {
            return Err("mutable receipt has another source/task/epoch".into());
        }
        let before = self
            .before
            .as_ref()
            .map(|b| Receipt::decode(b, &job, &result))
            .transpose()?
            .unwrap_or_else(|| Receipt::new(&job, &result));
        let after = Receipt::decode(&self.after, &job, &result)?;
        let rows = after
            .position
            .checked_sub(before.position)
            .filter(|n| *n > 0)
            .ok_or("mutable receipt does not advance")?;
        let cuts = after
            .transitions
            .checked_sub(before.transitions)
            .ok_or("mutable receipt cuts moved backwards")?;
        if p.before.phase != Phase::Solve
            || p.before.expanded != p.before.states
            || p.writes != rows
        {
            return Err("mutable receipt batch is not a solved source prefix".into());
        }
        let mut expected = p.before.clone();
        expected.solved = expected
            .solved
            .checked_add(rows)
            .ok_or("mutable solved count overflow")?;
        expected.transitions = expected
            .transitions
            .checked_add(u128::from(cuts))
            .ok_or("mutable transition overflow")?;
        if p.after.phase == Phase::Verify {
            if expected.solved != expected.states || after.position != job.states {
                return Err("mutable receipt finishes source before its task".into());
            }
            let mut e = epoch.clone();
            e.begin_verify(&mut expected);
        } else if p.after.phase == Phase::Solve {
            let saved = p.after.cursor.ok_or("mutable receipt lost source cursor")?;
            let (bucket, _) = source.layout.cursor(&saved)?;
            if bucket[0] != job.layer
                || p.before.cursor.is_some_and(|old| old >= saved)
                || expected.solved >= expected.states
            {
                return Err("mutable receipt cursor is not an advancing task prefix".into());
            }
            expected.cursor = Some(saved);
        } else {
            return Err("invalid mutable receipt phase".into());
        }
        if expected.encode() != p.after.encode() {
            return Err("mutable receipt and source progress disagree".into());
        }
        Ok(())
    }
}
impl ShardedPositionStore {
    pub(in crate::positions::mutable) fn receipt_bytes(
        &self,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let tx = self.db.begin_read()?;
        match tx.open_table(RECEIPTS) {
            Ok(t) => Ok(t.get(key)?.map(|v| v.value().to_vec())),
            Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub(in crate::positions::mutable) fn commit_receipt(
        &self,
        tx: &redb::WriteTransaction,
        meta: &mut redb::Table<'_, u8, &[u8]>,
        p: &Pending,
    ) -> Result<()> {
        let data = meta.get(6)?.map(|v| v.value().to_vec());
        if p.receipt.is_none() {
            if data.is_some() {
                return Err("unowned mutable receipt step".into());
            }
            return Ok(());
        }
        let step = ReceiptStep::decode(&self.layout, p, &data.ok_or("receipt step disappeared")?)?;
        step.validate(self, p, &Epoch::read(meta)?)?;
        let mut receipts = tx.open_table(RECEIPTS)?;
        if receipts
            .get(step.key.as_slice())?
            .map(|v| v.value().to_vec())
            != step.before
        {
            return Err("mutable receipt before image changed".into());
        }
        receipts.insert(step.key.as_slice(), step.after.as_slice())?;
        meta.remove(6)?;
        Ok(())
    }
}
