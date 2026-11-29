use super::*;
use std::{
    io::{Read, Write},
    ops::Bound::{Excluded, Included, Unbounded},
};

impl ShardedPositionStore {
    pub(super) fn path(&self, p: Part) -> PathBuf {
        self.root
            .join("parts")
            .join(format!("{:02x}", p[0]))
            .join(format!("{:04x}.r818ms", u16::from_be_bytes([p[1], p[2]])))
    }
    pub(super) fn with_part<T>(
        &self,
        p: Part,
        create: bool,
        f: impl FnOnce(&Database) -> Result<T>,
    ) -> Result<T> {
        self.layout.check_part(p)?;
        let mut pool = self
            .pool
            .lock()
            .map_err(|_| "mutable shard cache poisoned")?;
        if let Some(at) = pool.entries.iter().position(|e| e.0 == p) {
            let entry = pool.entries.remove(at).unwrap();
            pool.entries.push_back(entry);
        } else {
            if pool.entries.len() == self.limits.open_shards {
                pool.entries.pop_front();
            }
            let path = self.path(p);
            let parent = crate::pack::parent(&path);
            for dir in [self.root.join("parts"), parent.to_path_buf()] {
                if dir
                    .symlink_metadata()
                    .is_ok_and(|m| !m.is_dir() || m.file_type().is_symlink())
                {
                    return Err("mutable shard directory must not be a symlink".into());
                }
                if create && !dir.try_exists()? {
                    std::fs::create_dir(&dir)?;
                    backend::sync_dir(crate::pack::parent(&dir))?;
                }
            }
            let owner = path.with_extension("creating");
            let spec = self.layout.spec(p);
            let existed = path.try_exists()?;
            if owner.try_exists()? {
                if owner.symlink_metadata()?.file_type().is_symlink() {
                    return Err("mutable creation reservation is a symlink".into());
                }
                let mut b = Vec::new();
                std::fs::File::open(&owner)?.take(188).read_to_end(&mut b)?;
                if b != spec {
                    return Err("mutable shard has another creation owner".into());
                }
            } else if create && !existed {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&owner)?;
                file.write_all(&spec)?;
                file.sync_all()?;
                backend::sync_dir(parent)?;
            }
            let db = backend::database(
                &path,
                self.limits.each(),
                self.limits.shard_file_bytes,
                create,
            )?;
            let initialized = {
                let tx = db.begin_read()?;
                match tx.open_table(SHARD_META) {
                    Ok(t) => t.get(0)?.map(|v| v.value().to_vec()),
                    Err(redb::TableError::TableDoesNotExist(_)) => None,
                    Err(e) => return Err(e.into()),
                }
            };
            if let Some(found) = initialized {
                if found != spec {
                    return Err("mutable shard belongs to another source or route".into());
                }
            } else {
                if !create || !owner.try_exists()? {
                    return Err("uninitialized/unowned mutable shard".into());
                }
                let mut tx = db.begin_write()?;
                tx.set_durability(Durability::Immediate);
                {
                    let mut meta = tx.open_table(SHARD_META)?;
                    meta.insert(0, spec.as_slice())?;
                    meta.insert(1, Stats::default().encode().as_slice())?;
                    tx.open_table(ROWS)?;
                }
                tx.commit()?;
            }
            backend::sync_dir(parent)?;
            if owner.try_exists()? {
                std::fs::remove_file(owner)?;
                backend::sync_dir(parent)?;
            }
            {
                let tx = db.begin_read()?;
                let meta = tx.open_table(SHARD_META)?;
                let stats = Stats::decode(
                    meta.get(1)?
                        .ok_or("missing mutable shard statistics")?
                        .value(),
                )?;
                if tx.open_table(ROWS)?.len()? != stats.rows {
                    return Err("mutable shard row count is inconsistent".into());
                }
            }
            pool.entries.push_back((p, db));
            pool.peak = pool.peak.max(pool.entries.len());
        }
        let result = f(&pool.entries.back().unwrap().1);
        if result.is_err() {
            pool.entries.pop_back();
        }
        result
    }
    pub(super) fn shard_stats(db: &Database) -> Result<Stats> {
        let tx = db.begin_read()?;
        let meta = tx.open_table(SHARD_META)?;
        Stats::decode(
            meta.get(1)?
                .ok_or("missing mutable shard statistics")?
                .value(),
        )
    }
    pub(super) fn lookup(&self, key: GraphKey) -> Result<Option<Row>> {
        let bucket = self.config.bucket(key);
        let part = self.layout.part(bucket);
        let Some(stats) = self.part_stats(part)? else {
            return Ok(None);
        };
        let low = self.layout.key(bucket, 0);
        let high = self.layout.key(bucket, self.layout.rank_mask(bucket[0]));
        self.with_part(part, false, |db| {
            if Self::shard_stats(db)? != stats {
                return Err("mutable shard revision disagrees with its committed catalog".into());
            }
            let tx = db.begin_read()?;
            let rows = tx.open_table(ROWS)?;
            let mut found = None;
            for entry in rows.range(low.as_slice()..=high.as_slice())? {
                let (k, v) = entry?;
                let row = self.layout.row(&self.config, part, k.value(), v.value())?;
                if row.canonical.key == key {
                    if found.is_some() {
                        return Err("duplicate mutable graph identity".into());
                    }
                    found = Some(row);
                }
            }
            Ok(found)
        })
    }
    pub(super) fn require_cursor(&self, c: crate::format::DiskKey) -> Result<()> {
        let (bucket, rank) = self.layout.cursor(&c)?;
        let part = self.layout.part(bucket);
        let key = self.layout.key(bucket, rank);
        let stats = self
            .part_stats(part)?
            .ok_or("mutable cursor part is missing")?;
        self.with_part(part, false, |db| {
            if Self::shard_stats(db)? != stats {
                return Err("mutable cursor shard revision mismatch".into());
            }
            let tx = db.begin_read()?;
            let rows = tx.open_table(ROWS)?;
            let v = rows
                .get(key.as_slice())?
                .ok_or("mutable cursor row is missing")?;
            let row = self.layout.row(&self.config, part, &key, v.value())?;
            if row.cursor() != c {
                return Err("mutable cursor encoding mismatch".into());
            }
            Ok(())
        })
    }
    pub(super) fn next(&self, p: &Progress) -> Result<Option<Row>> {
        self.next_range(p, 0, self.config.size.edge_count())
    }
    pub(super) fn next_range(&self, p: &Progress, first: u8, last: u8) -> Result<Option<Row>> {
        if first > last {
            return Ok(None);
        }
        if last > self.config.size.edge_count() {
            return Err("mutable scan exceeds its board".into());
        }
        let descending = p.phase == Phase::Census;
        let cursor = p.cursor.map(|c| self.layout.cursor(&c)).transpose()?;
        let part = cursor.map(|(b, _)| self.layout.part(b));
        let lower = [first, 0, 0];
        let upper = [last + 1, 0, 0];
        if part.is_some_and(|id| if descending { id < lower } else { id >= upper }) {
            return Ok(None);
        }
        let tx = self.db.begin_read()?;
        let parts = tx.open_table(PARTS)?;
        let start = if !descending && part.is_some_and(|id| id > lower) {
            Included(part.as_ref().unwrap().as_slice())
        } else {
            Included(lower.as_slice())
        };
        let end = if descending && part.is_some_and(|id| id < upper) {
            Included(part.as_ref().unwrap().as_slice())
        } else {
            Excluded(upper.as_slice())
        };
        let mut range = parts.range::<&[u8]>((start, end))?;
        loop {
            let item = if descending {
                range.next_back()
            } else {
                range.next()
            };
            let Some(item) = item else { return Ok(None) };
            let (k, v) = item?;
            let id: Part = k.value().try_into()?;
            let stats = Stats::decode(v.value())?;
            if stats.rows == 0 {
                return Err("empty mutable part in catalog".into());
            }
            let key = cursor
                .filter(|_| part == Some(id))
                .map(|(b, r)| self.layout.key(b, r));
            let row = self.with_part(id, false, |db| {
                if Self::shard_stats(db)? != stats {
                    return Err("mutable shard revision disagrees with catalog".into());
                }
                let tx = db.begin_read()?;
                let table = tx.open_table(ROWS)?;
                let mut rows = if let Some(key) = key.as_ref() {
                    if descending {
                        table.range::<&[u8]>((Unbounded, Excluded(key.as_slice())))?
                    } else {
                        table.range::<&[u8]>((Excluded(key.as_slice()), Unbounded))?
                    }
                } else {
                    table.range::<&[u8]>(..)?
                };
                let item = if descending {
                    rows.next_back()
                } else {
                    rows.next()
                };
                item.map(|item| {
                    let (k, v) = item?;
                    self.layout.row(&self.config, id, k.value(), v.value())
                })
                .transpose()
            })?;
            if row.is_some() {
                return Ok(row);
            }
        }
    }
}
