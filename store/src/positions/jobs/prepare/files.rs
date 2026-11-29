use super::*;

pub(super) const JOURNAL: &str = "preparation.r818db";
pub(super) const DATA: &str = "data.pending";
pub(super) const INDEX_FILE: &str = "index.pending";
const COMPLETE_MAGIC: &[u8; 8] = b"R818PC01";
const COMPLETE_BYTES: usize = 16 + 384 + 640;
const TABLE: redb::TableDefinition<u8, &[u8]> = redb::TableDefinition::new("r818_preparation_v1");
pub(super) struct Journal {
    pub db: Option<redb::Database>,
    file: File,
    pub context: Context,
    pub root: PathBuf,
}
impl Journal {
    pub fn open(root: &Path, branches: u64, cache: usize) -> Result<(Self, Checkpoint)> {
        if !root.is_dir() {
            return Err("preparation output must be an owned directory".into());
        }
        let mut file = mutable_file(&root.join(JOURNAL))?;
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic == COMPLETE_MAGIC {
            if file.metadata()?.len() != COMPLETE_BYTES as u64 {
                return Err("invalid completed preparation length".into());
            }
            let mut bytes = [0; COMPLETE_BYTES];
            bytes[..8].copy_from_slice(&magic);
            file.read_exact(&mut bytes[8..])?;
            if u32::from_le_bytes(bytes[8..12].try_into()?) != 1
                || u32::from_le_bytes(bytes[12..16].try_into()?) != COMPLETE_BYTES as u32
            {
                return Err("invalid completed preparation header".into());
            }
            let context = Context::decode(&bytes[16..400], branches)?;
            let p = Checkpoint::decode(&bytes[400..], &context)?;
            if !p.done {
                return Err("completed preparation contains an unfinished checkpoint".into());
            }
            return Ok((
                Self {
                    db: None,
                    file,
                    context,
                    root: root.into(),
                },
                p,
            ));
        }
        let db = redb::Database::builder()
            .set_cache_size(cache)
            .open(root.join(JOURNAL))?;
        let (context, p) = {
            let tx = db.begin_read()?;
            let t = tx.open_table(TABLE)?;
            let c = Context::decode(
                t.get(0)?.ok_or("missing preparation context")?.value(),
                branches,
            )?;
            let p = Checkpoint::decode(
                t.get(1)?.ok_or("missing preparation checkpoint")?.value(),
                &c,
            )?;
            (c, p)
        };
        require_same_file(&file, &root.join(JOURNAL))?;
        Ok((
            Self {
                db: Some(db),
                file,
                context,
                root: root.into(),
            },
            p,
        ))
    }
    pub fn create(root: &Path, c: Context, cache: usize) -> Result<(Self, Checkpoint)> {
        let temporary = crate::pack::Temporary::new(crate::pack::parent(root))?;
        let db = redb::Database::builder()
            .set_cache_size(cache)
            .create(temporary.0.join(JOURNAL))?;
        let mut tx = db.begin_write()?;
        tx.set_durability(redb::Durability::Immediate);
        {
            let mut t = tx.open_table(TABLE)?;
            t.insert(0, c.encode().as_slice())?;
            t.insert(1, Checkpoint::default().encode(&c).as_slice())?;
        }
        tx.commit()?;
        drop(db);
        new_file(&temporary.0.join("volumes.txt"))?.sync_all()?;
        write_manifest(&temporary.0, &c, &Checkpoint::default())?;
        sync_dir(&temporary.0)?;
        if root.try_exists()? {
            return Err("preparation output appeared during initialization".into());
        }
        fs::rename(&temporary.0, root)?;
        sync_dir(crate::pack::parent(root))?;
        Self::open(root, c.template.config.graph.branches, cache)
    }
    pub fn save(&self, p: &Checkpoint) -> Result<()> {
        let bytes = p.encode(&self.context);
        Checkpoint::decode(&bytes, &self.context)?;
        let db = self
            .db
            .as_ref()
            .ok_or("completed preparation is immutable")?;
        let mut tx = db.begin_write()?;
        tx.set_durability(redb::Durability::Immediate);
        {
            tx.open_table(TABLE)?.insert(1, bytes.as_slice())?;
        }
        tx.commit()?;
        write_manifest(&self.root, &self.context, p)
    }

    /// Replace only a complete journal with the same checked metadata in a
    /// fixed-size file. The caller holds its source gate. Existing complete
    /// journals remain readable until the synced replacement is renamed.
    pub fn finish(mut self, p: &Checkpoint) -> Result<(u64, u64)> {
        let path = self.root.join(JOURNAL);
        if !p.done || self.db.is_none() {
            let bytes = require_same_file(&self.file, &path)?;
            if p.done {
                // A previous process may have renamed this checkpoint but
                // exited before syncing its directory. Acknowledge that
                // publication durably before reporting a successful replay.
                sync_dir(&self.root)?;
            }
            return Ok((bytes, 0));
        }
        let checkpoint = p.encode(&self.context);
        Checkpoint::decode(&checkpoint, &self.context)?;
        let mut bytes = [0; COMPLETE_BYTES];
        bytes[..8].copy_from_slice(COMPLETE_MAGIC);
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&(COMPLETE_BYTES as u32).to_le_bytes());
        bytes[16..400].copy_from_slice(&self.context.encode());
        bytes[400..].copy_from_slice(&checkpoint);
        let temporary = crate::pack::Temporary::new(&self.root)?;
        let staged = temporary.0.join("completed");
        let mut file = new_file(&staged)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        // Close redb before replacement, including on platforms where an open
        // database prevents rename. Concurrent replay can only read this
        // already-complete checkpoint; it cannot append more prepared rows.
        drop(self.db.take());
        let old_bytes = require_same_file(&self.file, &path)?;
        drop(self.file);
        fs::rename(&staged, &path)?;
        sync_dir(&self.root)?;
        Ok((
            COMPLETE_BYTES as u64,
            old_bytes.saturating_sub(COMPLETE_BYTES as u64),
        ))
    }
}
fn mutable_file(path: &Path) -> Result<File> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("preparation requires regular files, without symbolic links".into());
    }
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?)
}
fn require_same_file(file: &File, path: &Path) -> Result<u64> {
    let expected = file.metadata()?;
    let found = path.symlink_metadata()?;
    let same = expected.len() == found.len() && expected.modified()? == found.modified()?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        same && expected.dev() == found.dev() && expected.ino() == found.ino()
    };
    if !same || !found.is_file() || found.file_type().is_symlink() {
        return Err("preparation journal was replaced or changed; keeping it".into());
    }
    Ok(found.len())
}
pub(super) fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    Ok(())
}
pub(super) fn write_manifest(root: &Path, c: &Context, p: &Checkpoint) -> Result<()> {
    let generation = c
        .template
        .generation
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let manifest = format!(
        "{{\"backend\":\"position-job-stream-v1\",\"solve_epoch\":\"{}\",\"generation\":\"{generation}\",\"layer\":{},\"partition_bits\":{},\"complete\":{},\"states\":\"{}\",\"jobs\":\"{}\",\"volumes\":\"{}\",\"prepared_states\":\"{}\",\"prepared_jobs\":\"{}\",\"max_job_states\":\"{}\",\"order\":\"volumes.txt\",\"volume_bytes\":{},\"input_max_remaining\":{}}}\n",
        c.template.epoch,
        c.template.layer,
        c.template.bits,
        p.done,
        p.sealed_rows,
        p.sealed_jobs,
        p.volumes,
        p.rows,
        p.jobs,
        p.max_task,
        c.volume_bytes,
        if c.template.layer == 0 {
            "null".into()
        } else {
            (c.template.layer - 1).to_string()
        }
    );
    if manifest.len() as u64 > MANIFEST_RESERVE {
        return Err("preparation manifest exceeds its reserved bound".into());
    }
    if let Ok(file) = File::open(root.join("manifest.json")) {
        let mut old = Vec::new();
        file.take(MANIFEST_RESERVE + 1).read_to_end(&mut old)?;
        if old == manifest.as_bytes() {
            return Ok(());
        }
    }
    let pending = root.join("manifest.pending");
    if pending
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("preparation files must not be symbolic links".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&pending)?;
    file.write_all(manifest.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(pending, root.join("manifest.json"))?;
    sync_dir(root)
}
pub(super) fn recover(j: &Journal, p: &Checkpoint) -> Result<Option<Volume>> {
    let mut listing = mutable_file(&j.root.join("volumes.txt"))?;
    let length = p
        .volumes
        .checked_mul(26)
        .ok_or("preparation listing size overflow")?;
    if listing.metadata()?.len() < length {
        return Err("preparation listing lost committed bytes".into());
    }
    if listing.metadata()?.len() != length {
        listing.set_len(length)?;
        listing.sync_all()?;
    }
    listing.seek(SeekFrom::Start(length))?;
    let Some(a) = &p.active else {
        for name in [DATA, INDEX_FILE] {
            let path = j.root.join(name);
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        return Ok(None);
    };
    let data_path = j.root.join(DATA);
    if !data_path.try_exists()? {
        if !p.sealing || p.copied != a.header.jobs * INDEX {
            return Err("preparation lost its active volume".into());
        }
        let book = Bundle::open(
            &j.root.join(format!("{:016x}.r818jobs", p.volumes)),
            j.context.template.config.graph.branches,
        )?;
        if book.header.encode() != a.header.encode() {
            return Err("renamed preparation volume has wrong binding".into());
        }
        return Ok(None);
    }
    let data = mutable_file(&data_path)?;
    let index_path = j.root.join(INDEX_FILE);
    let index = mutable_file(&index_path)?;
    if data.metadata()?.len() < a.data_len || index.metadata()?.len() < a.header.jobs * INDEX {
        return Err("preparation lost committed file data".into());
    }
    data.set_len(a.data_len)?;
    index.set_len(a.header.jobs * INDEX)?;
    let mut file = BufWriter::new(data);
    if let Some(task) = &a.task {
        let mut h = task.header.clone();
        h.payload_crc = task.crc;
        file.seek(SeekFrom::Start(task.start))?;
        file.write_all(&h.encode())?;
    }
    file.seek(SeekFrom::Start(a.data_len))?;
    let mut index = BufWriter::new(index);
    index.seek(SeekFrom::End(0))?;
    Ok(Some(Volume {
        header: a.header.clone(),
        file,
        index,
        index_path,
        task: a.task.clone(),
        used: a.used,
        max_task: a.max_task,
    }))
}
pub(super) fn new_volume(j: &Journal, p: &Checkpoint) -> Result<Volume> {
    let mut file = BufWriter::new(new_file(&j.root.join(DATA))?);
    file.write_all(&[0; HEADER])?;
    let index_path = j.root.join(INDEX_FILE);
    let index = BufWriter::new(new_file(&index_path)?);
    let mut header = BundleHeader {
        template: j.context.template.clone(),
        first: p.jobs,
        jobs: 0,
        states: 0,
        index: 0,
        bytes: 0,
        index_crc: 0,
    };
    header.index_crc = header.seed();
    Ok(Volume {
        header,
        file,
        index,
        index_path,
        task: None,
        used: HEADER as u64,
        max_task: 0,
    })
}
pub(super) fn save_files(
    j: &Journal,
    p: &mut Checkpoint,
    volume: &mut Option<Volume>,
) -> Result<()> {
    if let Some(v) = volume {
        v.file.flush()?;
        v.index.flush()?;
        v.file.get_ref().sync_all()?;
        v.index.get_ref().sync_all()?;
        p.active = Some(Active {
            header: v.header.clone(),
            task: v.task.clone(),
            used: v.used,
            max_task: v.max_task,
            data_len: v.file.stream_position()?,
        });
        p.max_task = p
            .max_task
            .max(v.max_task)
            .max(v.task.as_ref().map(|t| t.header.states).unwrap_or(0));
        p.peak_index = p.peak_index.max(v.header.jobs * INDEX);
    }
    j.save(p)
}
pub(super) fn publish(j: &Journal, p: &mut Checkpoint, mut volume: Option<Volume>) -> Result<()> {
    let a = p
        .active
        .as_ref()
        .ok_or("missing sealed preparation state")?;
    if p.copied != a.header.jobs * INDEX {
        return Err("preparation volume index is not complete".into());
    }
    let target = j.root.join(format!("{:016x}.r818jobs", p.volumes));
    if let Some(v) = &mut volume {
        v.file.seek(SeekFrom::Start(0))?;
        v.file.write_all(&a.header.encode())?;
        v.file.flush()?;
        v.file.get_ref().sync_all()?;
        if target.try_exists()? {
            return Err("preparation volume destination already exists".into());
        }
    }
    drop(volume);
    if j.root.join(DATA).try_exists()? {
        fs::rename(j.root.join(DATA), &target)?;
        sync_dir(&j.root)?;
    }
    let mut list = mutable_file(&j.root.join("volumes.txt"))?;
    list.seek(SeekFrom::Start(p.volumes * 26))?;
    writeln!(list, "{:016x}.r818jobs", p.volumes)?;
    list.sync_all()?;
    drop(list);
    p.volumes += 1;
    p.sealed_rows = p.rows;
    p.sealed_jobs = p.jobs;
    p.published = p.last;
    p.sealed_bytes = p
        .sealed_bytes
        .checked_add(a.used)
        .ok_or("prepared artifact size overflow")?;
    p.max_volume = p.max_volume.max(a.used);
    p.max_task = p.max_task.max(a.max_task);
    p.peak_index = p.peak_index.max(a.header.jobs * INDEX);
    p.active = None;
    p.sealing = false;
    p.copied = 0;
    p.done = p.final_volume;
    p.final_volume = false;
    j.save(p)?;
    if j.root.join(INDEX_FILE).try_exists()? {
        fs::remove_file(j.root.join(INDEX_FILE))?;
        sync_dir(&j.root)?;
    }
    Ok(())
}
