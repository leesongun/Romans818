use super::*;
use redb::{StorageBackend, backends::FileBackend};
use std::io;

#[derive(Debug)]
struct Capped {
    inner: FileBackend,
    cap: u64,
}
impl StorageBackend for Capped {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn read(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        self.inner.read(offset, len)
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.check(len)?;
        self.inner.set_len(len)
    }
    fn sync_data(&self, eventual: bool) -> io::Result<()> {
        self.inner.sync_data(eventual)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.check(
            offset
                .checked_add(data.len() as u64)
                .ok_or_else(|| io::Error::other("mutable file offset overflow"))?,
        )?;
        self.inner.write(offset, data)
    }
}
impl Capped {
    fn check(&self, len: u64) -> io::Result<()> {
        if len > self.cap {
            Err(io::Error::other(
                "mutable database file cap exceeded; reopen with a larger cap",
            ))
        } else {
            Ok(())
        }
    }
}
pub(super) fn database(path: &Path, cache: usize, cap: u64, create: bool) -> Result<Database> {
    if path
        .symlink_metadata()
        .is_ok_and(|m| !m.is_file() || m.file_type().is_symlink())
    {
        return Err("mutable database must be a regular file without a symbolic link".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    if create {
        options.create(true);
    }
    let file = options.open(path)?;
    if file.metadata()?.len() > cap {
        return Err("existing mutable database exceeds its file cap".into());
    }
    if !create && file.metadata()?.len() == 0 {
        return Err("empty mutable database".into());
    }
    let backend = Capped {
        inner: FileBackend::new(file)?,
        cap,
    };
    let mut builder = Database::builder();
    builder
        .set_cache_size(cache)
        .create_with_file_format_v3(true);
    Ok(builder.create_with_backend(backend)?)
}
pub(super) fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capped_files_reject_growth_and_recover_the_last_durable_transaction() {
        let path = std::env::temp_dir().join(format!("r818-mutable-cap-{}.db", std::process::id()));
        assert!(!path.exists());
        const T: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("cap-test");
        let db = database(&path, 1 << 20, 64 << 20, true).unwrap();
        let tx = db.begin_write().unwrap();
        {
            tx.open_table(T)
                .unwrap()
                .insert(0, b"kept".as_slice())
                .unwrap();
        }
        tx.commit().unwrap();
        drop(db);
        let cap = path.metadata().unwrap().len();
        let db = database(&path, 1 << 20, cap, false).unwrap();
        let result = (|| -> Result<()> {
            let tx = db.begin_write()?;
            {
                let mut t = tx.open_table(T)?;
                let bytes = vec![3; 65536];
                for i in 1..=128 {
                    t.insert(i, bytes.as_slice())?;
                }
            }
            tx.commit()?;
            Ok(())
        })();
        assert!(result.is_err());
        drop(db);
        assert!(path.metadata().unwrap().len() <= cap);
        let db = database(&path, 1 << 20, 64 << 20, false).unwrap();
        let tx = db.begin_read().unwrap();
        let t = tx.open_table(T).unwrap();
        assert_eq!(t.get(0).unwrap().unwrap().value(), b"kept");
        assert!(t.get(1).unwrap().is_none());
        drop(t);
        drop(tx);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
