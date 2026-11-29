use super::{codec::*, *};
use shark_engine::checksum;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub(in crate::positions) const INDEX: u64 = 32;
#[derive(Clone)]
pub(in crate::positions) struct BundleHeader {
    pub template: Header,
    pub first: u64,
    pub jobs: u64,
    pub states: u64,
    pub index: u64,
    pub bytes: u64,
    pub index_crc: u64,
}
impl BundleHeader {
    pub fn seed(&self) -> u64 {
        let h = &self.template;
        let mut crc = checksum::update(0, b"R818WB01");
        crc = checksum::update(crc, &h.config.encode());
        crc = checksum::update(crc, &h.generation);
        crc = checksum::update(crc, &[h.layer, h.bits]);
        crc = checksum::update(crc, &h.epoch.to_le_bytes());
        checksum::update(crc, &self.first.to_le_bytes())
    }
    pub fn encode(&self) -> [u8; HEADER] {
        let mut b = [0; HEADER];
        b[..8].copy_from_slice(b"R818WB01");
        b[8..12].copy_from_slice(&1u32.to_le_bytes());
        b[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
        let h = &self.template;
        b[16..168].copy_from_slice(&h.config.encode());
        b[168..184].copy_from_slice(&h.generation);
        b[184..186].copy_from_slice(&[h.layer, h.bits]);
        for (offset, value) in [
            (192, self.first),
            (200, self.jobs),
            (208, self.states),
            (216, self.index),
            (224, self.bytes),
            (232, self.index_crc),
            (248, h.epoch),
        ] {
            b[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        let crc = checksum::update(0, &b);
        b[240..248].copy_from_slice(&crc.to_le_bytes());
        b
    }
    pub(in crate::positions) fn decode(
        mut b: [u8; HEADER],
        actual: u64,
        branches: u64,
    ) -> Result<Self> {
        let saved = u64::from_le_bytes(b[240..248].try_into()?);
        b[240..248].fill(0);
        if &b[..8] != b"R818WB01"
            || u32::from_le_bytes(b[8..12].try_into()?) != 1
            || u32::from_le_bytes(b[12..16].try_into()?) != HEADER as u32
            || b[186..192].iter().any(|b| *b != 0)
            || checksum::update(0, &b) != saved
        {
            return Err("invalid packed job volume header".into());
        }
        let n = |i| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let config = Identity::decode(&b[16..168])?;
        config.validate(branches)?;
        let epoch = n(248);
        let result = Self {
            template: Header {
                epoch,
                kind: Kind::Job,
                config,
                generation: b[168..184].try_into()?,
                layer: b[184],
                bits: b[185],
                prefix: 0,
                states: 0,
                ordinal: 0,
                payload_crc: 0,
                job_header_crc: 0,
                job_payload_crc: 0,
                transitions: 0,
            },
            first: n(192),
            jobs: n(200),
            states: n(208),
            index: n(216),
            bytes: n(224),
            index_crc: n(232),
        };
        let h = &result.template;
        if (epoch == 0) != (h.config.version == 1)
            || h.bits > 16
            || h.bits > h.config.hash_bits
            || h.layer > h.config.graph.root.graph()?.edge_count()
            || result.jobs == 0
            || result.jobs > result.states
            || result.states
                > shark_engine::tablebase::index::combinations(h.config.size.edge_count(), h.layer)
            || result.first.checked_add(result.jobs).is_none()
            || result.index < HEADER as u64
            || result.bytes != actual
            || result
                .jobs
                .checked_mul(INDEX)
                .and_then(|n| n.checked_add(result.index))
                != Some(actual)
        {
            return Err("invalid packed job volume bounds or epoch".into());
        }
        Ok(result)
    }
    pub fn index_row(&self, slot: u64, offset: u64, header: &Header) -> Result<[u8; 32]> {
        let mut b = [0; 32];
        b[..8].copy_from_slice(&offset.to_le_bytes());
        b[8..16].copy_from_slice(&header.file_bytes()?.to_le_bytes());
        b[16..24].copy_from_slice(&header.crc().to_le_bytes());
        let crc = checksum::update(checksum::update(self.seed(), &slot.to_le_bytes()), &b[..24]);
        b[24..].copy_from_slice(&crc.to_le_bytes());
        Ok(b)
    }
}

pub(in crate::positions) struct Bundle {
    pub header: BundleHeader,
    file: File,
    path: PathBuf,
    branches: u64,
}
impl Bundle {
    pub fn open(path: &Path, branches: u64) -> Result<Self> {
        let mut file = File::open(path)?;
        let mut b = [0; HEADER];
        file.read_exact(&mut b)?;
        let header = BundleHeader::decode(b, file.metadata()?.len(), branches)?;
        Ok(Self {
            header,
            file,
            path: path.into(),
            branches,
        })
    }
    pub fn verify_index(&mut self, control: &mut Control<'_>) -> Result<()> {
        self.file.seek(SeekFrom::Start(self.header.index))?;
        let mut left = self.header.jobs * INDEX;
        let mut buffer = [0; 65536];
        let mut crc = self.header.seed();
        while left != 0 {
            checked(control)?;
            let n = left.min(buffer.len() as u64) as usize;
            self.file.read_exact(&mut buffer[..n])?;
            crc = checksum::update(crc, &buffer[..n]);
            left -= n as u64;
        }
        if crc != self.header.index_crc {
            return Err("packed volume index checksum mismatch".into());
        }
        Ok(())
    }
    pub fn job(&mut self, slot: u64) -> Result<Input> {
        let h = &self.header;
        if slot >= h.jobs {
            return Err("packed job slot is out of range".into());
        }
        self.file.seek(SeekFrom::Start(h.index + slot * INDEX))?;
        let mut b = [0; 32];
        self.file.read_exact(&mut b)?;
        let n = |i| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        if checksum::update(checksum::update(h.seed(), &slot.to_le_bytes()), &b[..24]) != n(24)
            || n(0) < HEADER as u64
            || n(8) < HEADER as u64
            || n(0).checked_add(n(8)).is_none_or(|end| end > h.index)
        {
            return Err("packed job index checksum or frame bounds failed".into());
        }
        let mut file = File::open(&self.path)?;
        let mut current = [0; HEADER];
        file.read_exact(&mut current)?;
        if current != h.encode() {
            return Err("packed job volume changed".into());
        }
        let job = Input::region(file, n(0), n(8), Kind::Job, self.branches)?;
        let j = &job.header;
        let t = &h.template;
        if j.crc() != n(16)
            || j.ordinal != h.first + slot
            || j.epoch != t.epoch
            || j.config != t.config
            || j.generation != t.generation
            || j.layer != t.layer
            || j.bits != t.bits
        {
            return Err("packed job frame disagrees with volume scope".into());
        }
        Ok(job)
    }
}

#[derive(Clone, Debug)]
pub struct BundleInfo {
    pub solve_epoch: u64,
    pub layer: u8,
    pub first_job: u64,
    pub jobs: u64,
    pub states: u64,
    pub file_bytes: u64,
}
pub fn bundle_info(path: impl AsRef<Path>, branches: u64) -> Result<BundleInfo> {
    let b = Bundle::open(path.as_ref(), branches)?.header;
    Ok(BundleInfo {
        solve_epoch: b.template.epoch,
        layer: b.template.layer,
        first_job: b.first,
        jobs: b.jobs,
        states: b.states,
        file_bytes: b.bytes,
    })
}
