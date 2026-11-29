use super::*;
use redb::{Durability, ReadableMultimapTable};

/// A logical invalidation fence: stale score bytes stay on disk until the
/// ascending solve replaces them. Census identities never need rewriting.
#[derive(Clone, Default)]
pub(super) struct Epoch {
    pub number: u64,
    pub active: bool,
    pub prefix_count: u64,
    pub prefix_cursor: Option<crate::format::DiskKey>,
}
impl Epoch {
    pub fn read(meta: &impl ReadableTable<u8, &'static [u8]>) -> Result<Self> {
        meta.get(2)?
            .map(|v| Self::decode(v.value()))
            .transpose()
            .map(|v| v.unwrap_or_default())
    }
    fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 96
            || &b[..8] != b"R818SE01"
            || b[16] > 1
            || b[17] > 1
            || b[18..24].iter().chain(&b[81..]).any(|v| *v != 0)
        {
            return Err("invalid solve-epoch metadata".into());
        }
        let epoch = Self {
            number: u64::from_le_bytes(b[8..16].try_into()?),
            active: b[16] == 1,
            prefix_count: u64::from_le_bytes(b[24..32].try_into()?),
            prefix_cursor: if b[17] == 1 {
                Some(b[32..81].try_into()?)
            } else {
                None
            },
        };
        if epoch.number == 0
            || (epoch.prefix_count != 0) != epoch.prefix_cursor.is_some()
            || (epoch.prefix_cursor.is_none() && b[32..81].iter().any(|v| *v != 0))
        {
            return Err("invalid solve-epoch counter or prefix".into());
        }
        Ok(epoch)
    }
    pub fn encode(&self) -> [u8; 96] {
        let mut b = [0; 96];
        b[..8].copy_from_slice(b"R818SE01");
        b[8..16].copy_from_slice(&self.number.to_le_bytes());
        b[16] = u8::from(self.active);
        b[17] = u8::from(self.prefix_cursor.is_some());
        b[24..32].copy_from_slice(&self.prefix_count.to_le_bytes());
        b[32..81].copy_from_slice(&self.prefix_cursor.unwrap_or([0; 49]));
        b
    }
    pub fn store(&self, meta: &mut redb::Table<'_, u8, &[u8]>) -> Result<()> {
        if self.number != 0 {
            meta.insert(2, self.encode().as_slice())?;
        }
        Ok(())
    }
    pub fn validate(&self, c: &Identity, p: &Progress) -> Result<()> {
        if (self.number == 0 && (c.version != 1 || self.active || self.prefix_count != 0))
            || (self.number != 0
                && (c.version != 2
                    || p.phase == Phase::Census
                    || self.active != (p.phase == Phase::Solve)))
            || self.prefix_count > p.states
            || (p.phase == Phase::Solve && self.prefix_count > p.solved)
            || ([Phase::Verify, Phase::Complete].contains(&p.phase)
                && self.prefix_count > p.verified)
        {
            return Err("solve epoch disagrees with source schema or progress".into());
        }
        if let Some(saved) = self.prefix_cursor {
            let (bucket, rank) = cursor(&saved)?;
            if bucket[0] > c.size.edge_count()
                || rank
                    >= shark_engine::tablebase::index::combinations(c.size.edge_count(), bucket[0])
                || (p.phase != Phase::Complete && p.cursor.is_none_or(|cur| cur < saved))
            {
                return Err("invalid verified-prefix cursor in solve epoch".into());
            }
        }
        Ok(())
    }
    pub fn begin_verify(&mut self, p: &mut Progress) {
        p.phase = Phase::Verify;
        p.cursor = self.prefix_cursor;
        p.verified = self.prefix_count;
        self.active = false;
    }
    pub fn require(&self, c: &Identity, p: &Progress, number: u64) -> Result<()> {
        self.validate(c, p)?;
        if self.number != number {
            return Err("worker job belongs to a stale solve epoch".into());
        }
        Ok(())
    }
    pub fn fresh_bound(
        c: &Identity,
        p: &Progress,
        states: &impl ReadableMultimapTable<&'static [u8], &'static [u8]>,
    ) -> Result<Option<u8>> {
        Ok(match p.phase {
            Phase::Census => None,
            Phase::Verify | Phase::Complete => Some(c.graph.root.graph()?.edge_count()),
            Phase::Solve if p.cursor.is_none() => None,
            Phase::Solve => Some(
                index::next(states, c, p)?
                    .map(|r| r.bucket[0].saturating_sub(1))
                    .unwrap_or(c.graph.root.graph()?.edge_count()),
            ),
        })
    }
    pub fn ensure_fresh(
        &self,
        c: &Identity,
        p: &Progress,
        states: &impl ReadableMultimapTable<&'static [u8], &'static [u8]>,
        bound: u8,
    ) -> Result<()> {
        self.validate(c, p)?;
        if self.active && Self::fresh_bound(c, p, states)?.is_none_or(|fresh| bound > fresh) {
            return Err(
                "publication would include scores not recomputed in this solve epoch".into(),
            );
        }
        Ok(())
    }
}
impl PositionStore {
    /// Start a new fenced solve using the existing census. Old score bytes are
    /// stale above the new cursor until durably replaced. Optionally retain
    /// the prefix committed by an interrupted/failed verification pass.
    pub fn restart_solving(&mut self, from_verified: bool) -> Result<Status> {
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate);
        let mut config = self.config.clone();
        config.version = 2;
        {
            let mut meta = tx.open_table(META)?;
            let mut p =
                Progress::decode(meta.get(1)?.ok_or("missing position checkpoint")?.value())?;
            let previous = Epoch::read(&meta)?;
            previous.validate(&self.config, &p)?;
            if p.phase == Phase::Census || p.expanded != p.states {
                return Err("recomputation requires a completed census".into());
            }
            if from_verified && p.phase != Phase::Verify {
                return Err("verified-prefix recovery requires the verification phase".into());
            }
            let mut epoch = Epoch {
                number: previous
                    .number
                    .checked_add(1)
                    .ok_or("solve epoch overflow")?,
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
