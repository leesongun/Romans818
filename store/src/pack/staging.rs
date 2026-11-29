use crate::Result;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) struct Temporary(pub PathBuf);
impl Temporary {
    pub fn new(parent: &Path) -> Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let path = parent.join(format!(
                ".pack-pending-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err("cannot create a unique graph-pack staging directory".into())
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Logical owned staging bytes. Inputs, an existing destination, and filesystem
/// metadata are additional; the final artifact leaves staging on publication.
pub(crate) struct Scratch {
    limit: u64,
    current: u64,
    pub peak: u64,
    pub written: u64,
}
impl Scratch {
    pub fn pending(&self) -> u64 {
        self.current
    }
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            current: 0,
            peak: 0,
            written: 0,
        }
    }
    pub fn reserve(&mut self, bytes: u64) -> Result<()> {
        let next = self
            .current
            .checked_add(bytes)
            .ok_or("pack scratch size overflow")?;
        if next > self.limit {
            return Err("graph-pack export exceeds its scratch budget".into());
        }
        self.rewrite(bytes)?;
        self.current = next;
        self.peak = self.peak.max(next);
        Ok(())
    }
    pub fn rewrite(&mut self, bytes: u64) -> Result<()> {
        self.written = self
            .written
            .checked_add(bytes)
            .ok_or("pack write counter overflow")?;
        Ok(())
    }
    pub fn release(&mut self, bytes: u64) -> Result<()> {
        self.current = self
            .current
            .checked_sub(bytes)
            .ok_or("pack scratch accounting underflow")?;
        Ok(())
    }
    pub fn remove(&mut self, path: &Path) -> Result<()> {
        let bytes = fs::metadata(path)?.len();
        fs::remove_file(path)?;
        self.release(bytes)
    }
}
pub(crate) fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(crate) struct ArtifactBudget {
    limit: u64,
    pub bytes: u64,
}
impl ArtifactBudget {
    pub fn new(limit: u64) -> Self {
        Self { limit, bytes: 0 }
    }
    pub fn reserve(&mut self, bytes: u64) -> Result<()> {
        let next = self
            .bytes
            .checked_add(bytes)
            .ok_or("artifact size overflow")?;
        if next > self.limit {
            return Err("sharded export exceeds its artifact budget".into());
        }
        self.bytes = next;
        Ok(())
    }
}
