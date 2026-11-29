use super::*;
use shark_engine::checksum;
use std::time::{SystemTime, UNIX_EPOCH};

const FIXED: usize = 640;
const PATH_CAP: usize = 16_384;

/// File metadata is a replacement guard, not an integrity certificate. Callers
/// own these quiescent artifacts; other processes must not rewrite them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fingerprint {
    pub bytes: u64,
    modified: i128,
    device: u64,
    inode: u64,
}
impl Fingerprint {
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("retirement requires regular files, without symbolic links".into());
        }
        let modified = timestamp(metadata.modified()?);
        #[cfg(unix)]
        let (device, inode) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let (device, inode) = (0, 0);
        Ok(Some(Self {
            bytes: metadata.len(),
            modified,
            device,
            inode,
        }))
    }
    pub fn require(self, path: &Path) -> Result<bool> {
        match Self::read(path)? {
            None => Ok(false),
            Some(found) if found == self => Ok(true),
            Some(_) => Err("retirement artifact was replaced or changed; keeping it".into()),
        }
    }
    fn encode(self) -> [u8; 48] {
        let mut b = [0; 48];
        b[..8].copy_from_slice(&self.bytes.to_le_bytes());
        b[8..24].copy_from_slice(&self.modified.to_le_bytes());
        b[24..32].copy_from_slice(&self.device.to_le_bytes());
        b[32..40].copy_from_slice(&self.inode.to_le_bytes());
        b
    }
    fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 48 || b[40..].iter().any(|v| *v != 0) {
            return Err("invalid retirement file fingerprint".into());
        }
        Ok(Self {
            bytes: u64::from_le_bytes(b[..8].try_into()?),
            modified: i128::from_le_bytes(b[8..24].try_into()?),
            device: u64::from_le_bytes(b[24..32].try_into()?),
            inode: u64::from_le_bytes(b[32..40].try_into()?),
        })
    }
}
fn timestamp(t: SystemTime) -> i128 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

pub(in crate::positions) enum Binding {
    Job { job: Header, result: Header },
    Bundle(BundleHeader),
}
impl Binding {
    pub fn template(&self) -> &Header {
        match self {
            Self::Job { job, .. } => job,
            Self::Bundle(h) => &h.template,
        }
    }
    pub fn states(&self) -> u64 {
        match self {
            Self::Job { job, .. } => job.states,
            Self::Bundle(h) => h.states,
        }
    }
    pub fn packed(&self) -> bool {
        matches!(self, Self::Bundle(_))
    }
}
pub(super) struct Marker {
    pub binding: Binding,
    pub input: PathBuf,
    pub result: PathBuf,
    pub input_file: Fingerprint,
    pub result_file: Fingerprint,
}
impl Marker {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let input = path_bytes(&self.input)?;
        let result = path_bytes(&self.result)?;
        let mut b = vec![0; FIXED];
        b[..8].copy_from_slice(b"R818RT01");
        match &self.binding {
            Binding::Job { job, result } => {
                b[16..272].copy_from_slice(&job.encode());
                b[272..528].copy_from_slice(&result.encode());
            }
            Binding::Bundle(h) => {
                b[8] = 1;
                b[16..272].copy_from_slice(&h.encode());
            }
        }
        b[528..576].copy_from_slice(&self.input_file.encode());
        b[576..624].copy_from_slice(&self.result_file.encode());
        b[624..628].copy_from_slice(&(input.len() as u32).to_le_bytes());
        b[628..632].copy_from_slice(&(result.len() as u32).to_le_bytes());
        b.extend(input);
        b.extend(result);
        let crc = checksum::update(0, &b);
        b[632..640].copy_from_slice(&crc.to_le_bytes());
        Ok(b)
    }
    pub fn read(path: &Path, branches: u64) -> Result<Self> {
        Fingerprint::read(path)?.ok_or("missing retirement marker")?;
        let mut bytes = Vec::new();
        File::open(path)?
            .take((FIXED + 2 * PATH_CAP + 1) as u64)
            .read_to_end(&mut bytes)?;
        Self::decode(bytes, branches)
    }
    fn decode(mut b: Vec<u8>, branches: u64) -> Result<Self> {
        if !(FIXED..=FIXED + 2 * PATH_CAP).contains(&b.len())
            || &b[..8] != b"R818RT01"
            || b[8] > 1
            || b[9..16].iter().any(|v| *v != 0)
        {
            return Err("invalid retirement marker header".into());
        }
        let saved = u64::from_le_bytes(b[632..640].try_into()?);
        b[632..640].fill(0);
        if checksum::update(0, &b) != saved {
            return Err("retirement marker checksum mismatch".into());
        }
        let a = u32::from_le_bytes(b[624..628].try_into()?) as usize;
        let c = u32::from_le_bytes(b[628..632].try_into()?) as usize;
        if a == 0 || c == 0 || a > PATH_CAP || c > PATH_CAP || FIXED + a + c != b.len() {
            return Err("invalid retirement path lengths".into());
        }
        let input = PathBuf::from(std::str::from_utf8(&b[FIXED..FIXED + a])?);
        let result = PathBuf::from(std::str::from_utf8(&b[FIXED + a..])?);
        if !input.is_absolute() || !result.is_absolute() || input == result {
            return Err("invalid retirement artifact paths".into());
        }
        let input_file = Fingerprint::decode(&b[528..576])?;
        let result_file = Fingerprint::decode(&b[576..624])?;
        let binding = if b[8] == 0 {
            let job = Header::decode(b[16..272].try_into()?, input_file.bytes, branches)?;
            let result = Header::decode(b[272..528].try_into()?, result_file.bytes, branches)?;
            if !result.matches_job(&job) {
                return Err("retirement marker job/result binding failed".into());
            }
            Binding::Job { job, result }
        } else {
            if b[272..528].iter().any(|v| *v != 0) || result_file.bytes == 0 {
                return Err("invalid packed retirement result binding".into());
            }
            Binding::Bundle(BundleHeader::decode(
                b[16..272].try_into()?,
                input_file.bytes,
                branches,
            )?)
        };
        Ok(Self {
            binding,
            input,
            result,
            input_file,
            result_file,
        })
    }
}
fn path_bytes(p: &Path) -> Result<&[u8]> {
    let b = p
        .to_str()
        .ok_or("retirement paths must be UTF-8")?
        .as_bytes();
    if b.is_empty() || b.len() > PATH_CAP {
        return Err("retirement path exceeds its bounded encoding".into());
    }
    Ok(b)
}
