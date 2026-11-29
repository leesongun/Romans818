use super::*;
use shark_engine::{checksum, tablebase::index as colex};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
};

pub(in crate::positions) const HEADER: usize = 256;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::positions) enum Kind {
    Job,
    Result,
}
#[derive(Clone, Debug)]
pub(in crate::positions) struct Header {
    pub epoch: u64,
    pub kind: Kind,
    pub config: Identity,
    pub generation: [u8; 16],
    pub layer: u8,
    pub bits: u8,
    pub prefix: u16,
    pub states: u64,
    pub ordinal: u64,
    pub payload_crc: u64,
    pub job_header_crc: u64,
    pub job_payload_crc: u64,
    pub transitions: u64,
}
impl Header {
    pub fn width(&self) -> usize {
        if self.kind == Kind::Job {
            self.config.width(self.layer)
        } else {
            1
        }
    }
    pub fn file_bytes(&self) -> Result<u64> {
        self.states
            .checked_mul(self.width() as u64)
            .and_then(|n| n.checked_add(HEADER as u64))
            .ok_or_else(|| "position job length overflow".into())
    }
    pub fn seed(&self) -> u64 {
        let mut crc = checksum::update(0, &self.config.encode());
        crc = checksum::update(crc, &self.generation);
        crc = checksum::update(crc, &[self.layer, self.bits]);
        for field in [self.prefix as u64, self.ordinal] {
            crc = checksum::update(crc, &field.to_le_bytes());
        }
        if self.epoch != 0 {
            crc = checksum::update(
                checksum::update(crc, b"R818JOB2"),
                &self.epoch.to_le_bytes(),
            );
        }
        if self.kind == Kind::Result {
            crc = checksum::update(crc, &self.job_header_crc.to_le_bytes());
        }
        crc
    }
    pub fn encode(&self) -> [u8; HEADER] {
        let mut b = [0; HEADER];
        b[..8].copy_from_slice(match (self.kind, self.epoch == 0) {
            (Kind::Job, true) => b"R818WJ01",
            (Kind::Result, true) => b"R818WR01",
            (Kind::Job, false) => b"R818WJ02",
            (Kind::Result, false) => b"R818WR02",
        });
        b[8..12].copy_from_slice(&(if self.epoch == 0 { 1u32 } else { 2 }).to_le_bytes());
        b[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
        b[16..168].copy_from_slice(&self.config.encode());
        b[168..184].copy_from_slice(&self.generation);
        b[184] = self.layer;
        b[185] = self.bits;
        b[186..188].copy_from_slice(&self.prefix.to_le_bytes());
        for (offset, value) in [
            (192, self.states),
            (200, self.ordinal),
            (208, self.payload_crc),
            (216, self.job_header_crc),
            (232, self.job_payload_crc),
            (240, self.transitions),
        ] {
            b[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        b[248..256].copy_from_slice(&self.epoch.to_le_bytes());
        let crc = checksum::update(0, &b);
        b[224..232].copy_from_slice(&crc.to_le_bytes());
        b
    }
    pub fn crc(&self) -> u64 {
        u64::from_le_bytes(self.encode()[224..232].try_into().unwrap())
    }
    pub fn decode(mut b: [u8; HEADER], actual: u64, branches: u64) -> Result<Self> {
        let crc = u64::from_le_bytes(b[224..232].try_into()?);
        b[224..232].fill(0);
        let (kind, version) = match &b[..8] {
            b"R818WJ01" => (Kind::Job, 1),
            b"R818WR01" => (Kind::Result, 1),
            b"R818WJ02" => (Kind::Job, 2),
            b"R818WR02" => (Kind::Result, 2),
            _ => return Err("invalid position-job magic".into()),
        };
        if u32::from_le_bytes(b[8..12].try_into()?) != version
            || u32::from_le_bytes(b[12..16].try_into()?) != HEADER as u32
            || checksum::update(0, &b) != crc
            || b[188..192].iter().any(|v| *v != 0)
        {
            return Err("invalid position-job version, reserved bytes or header checksum".into());
        }
        let field = |i| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let h = Self {
            epoch: field(248),
            kind,
            config: Identity::decode(&b[16..168])?,
            generation: b[168..184].try_into()?,
            layer: b[184],
            bits: b[185],
            prefix: u16::from_le_bytes(b[186..188].try_into()?),
            states: field(192),
            ordinal: field(200),
            payload_crc: field(208),
            job_header_crc: field(216),
            job_payload_crc: field(232),
            transitions: field(240),
        };
        h.config.validate(branches)?;
        if (version == 1 && (h.epoch != 0 || h.config.version != 1))
            || (version == 2 && (h.epoch == 0 || h.config.version != 2))
            || h.layer > h.config.graph.root.graph()?.edge_count()
            || h.bits > 16
            || h.bits > h.config.hash_bits
            || u32::from(h.prefix) >= 1u32 << h.bits
            || h.states == 0
            || h.states > colex::combinations(h.config.size.edge_count(), h.layer)
            || h.file_bytes()? != actual
            || (kind == Kind::Job
                && (h.job_header_crc != 0 || h.job_payload_crc != 0 || h.transitions != 0))
            || (kind == Kind::Result
                && (u128::from(h.transitions) > u128::from(h.layer) * u128::from(h.states)
                    || (h.layer != 0 && h.transitions < h.states)))
        {
            return Err("invalid position-job scope, counts or length".into());
        }
        Ok(h)
    }
    pub fn matches_job(&self, job: &Self) -> bool {
        let mut expected = self.clone();
        expected.kind = Kind::Job;
        expected.payload_crc = self.job_payload_crc;
        expected.job_header_crc = 0;
        expected.job_payload_crc = 0;
        expected.transitions = 0;
        self.kind == Kind::Result
            && job.kind == Kind::Job
            && self.job_header_crc == job.crc()
            && expected.encode() == job.encode()
    }
    pub fn row(&self, rank_bytes: &[u8], value: Option<i8>) -> Result<super::super::format::Row> {
        let width = self.config.width(self.layer);
        if rank_bytes.len() != width {
            return Err("invalid position-job rank length".into());
        }
        let mut field = [0; 8];
        field[8 - width..].copy_from_slice(rank_bytes);
        let rank = u64::from_be_bytes(field);
        let remaining = colex::unrank(self.config.size.edge_count(), self.layer, rank)?;
        let drawn = self.config.size.edge_mask() ^ remaining;
        let canonical = shark_engine::topology::Graph::from_drawn(self.config.size, drawn)?
            .canonicalize(self.config.graph.branches);
        if !canonical.complete {
            return Err("position-job representative exceeded its labeling budget".into());
        }
        let bucket = self.config.bucket(canonical.key);
        let prefix = crate::pack::partition(
            u64::from_be_bytes(bucket[1..].try_into()?),
            self.config.hash_bits,
            self.bits,
        );
        if prefix != self.prefix {
            return Err("position-job representative is outside its partition".into());
        }
        let value = value.map(i16::from);
        if value.is_some_and(|v| {
            v.abs() > i16::from(canonical.coins) || (v - i16::from(canonical.coins)) % 2 != 0
        }) {
            return Err("worker score exceeds its coins or has wrong parity".into());
        }
        let encoded = self.config.encode_row(drawn, value)?;
        Ok(super::super::format::Row {
            bucket,
            rank,
            drawn,
            canonical,
            value,
            encoded,
        })
    }
    pub fn receipt_key(&self) -> Vec<u8> {
        let mut key = [0; 28];
        key[..16].copy_from_slice(&self.generation);
        key[16] = self.layer;
        key[17] = self.bits;
        key[18..20].copy_from_slice(&self.prefix.to_le_bytes());
        key[20..].copy_from_slice(&self.ordinal.to_le_bytes());
        if self.epoch == 0 {
            key.to_vec()
        } else {
            let mut encoded = self.epoch.to_le_bytes().to_vec();
            encoded.extend(key);
            encoded
        }
    }
}

pub(in crate::positions) struct Input {
    pub file: Box<dyn Bytes>,
    pub header: Header,
}
pub(in crate::positions) trait Bytes: Read + Seek {
    fn length(&self) -> Result<u64>;
}
struct FileBytes {
    file: BufReader<File>,
    base: u64,
    length: u64,
    container_length: u64,
}
impl Read for FileBytes {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let position = self.file.stream_position()?.saturating_sub(self.base);
        let n = (bytes.len() as u64).min(self.length.saturating_sub(position)) as usize;
        self.file.read(&mut bytes[..n])
    }
}
impl Seek for FileBytes {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let offset = match from {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => {
                i128::from(self.file.stream_position()?) - i128::from(self.base) + i128::from(n)
            }
            SeekFrom::End(n) => i128::from(self.length) + i128::from(n),
        };
        if offset < 0 || offset > i128::from(self.length) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "job seek outside frame",
            ));
        }
        self.file.seek(SeekFrom::Start(self.base + offset as u64))?;
        Ok(offset as u64)
    }
}
impl Bytes for FileBytes {
    fn length(&self) -> Result<u64> {
        if self.file.get_ref().metadata()?.len() != self.container_length {
            return Err("job container length changed".into());
        }
        Ok(self.length)
    }
}
impl Input {
    pub fn open(path: &Path, kind: Kind, branches: u64) -> Result<Self> {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        Self::region(file, 0, length, kind, branches)
    }
    pub fn region(file: File, base: u64, length: u64, kind: Kind, branches: u64) -> Result<Self> {
        let container_length = file.metadata()?.len();
        if base
            .checked_add(length)
            .is_none_or(|end| end > container_length)
        {
            return Err("job frame is outside its container".into());
        }
        let mut file = FileBytes {
            file: BufReader::new(file),
            base,
            length,
            container_length,
        };
        file.seek(SeekFrom::Start(0))?;
        Self::reader(Box::new(file), kind, branches)
    }
    pub fn reader(mut file: Box<dyn Bytes>, kind: Kind, branches: u64) -> Result<Self> {
        let mut bytes = [0; HEADER];
        file.read_exact(&mut bytes)?;
        let header = Header::decode(bytes, file.length()?, branches)?;
        if header.kind != kind {
            return Err("expected a position job or result of the correct kind".into());
        }
        Ok(Self { file, header })
    }
    pub fn verify(&mut self, control: &mut Control<'_>) -> Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut header = [0; HEADER];
        self.file.read_exact(&mut header)?;
        if header != self.header.encode() || self.file.length()? != self.header.file_bytes()? {
            return Err("position-job header or length changed".into());
        }
        let mut crc = self.header.seed();
        let mut remaining = self.header.file_bytes()? - HEADER as u64;
        let mut buffer = [0; 65536];
        while remaining != 0 {
            checked(control)?;
            let n = remaining.min(buffer.len() as u64) as usize;
            self.file.read_exact(&mut buffer[..n])?;
            crc = checksum::update(crc, &buffer[..n]);
            remaining -= n as u64;
        }
        if crc != self.header.payload_crc {
            return Err("position-job payload checksum mismatch".into());
        }
        self.seek(0)?;
        checked(control)
    }
    pub fn seek(&mut self, ordinal: u64) -> Result<()> {
        if ordinal > self.header.states {
            return Err("position-job ordinal outside its file".into());
        }
        self.file.seek(SeekFrom::Start(
            HEADER as u64 + ordinal * self.header.width() as u64,
        ))?;
        Ok(())
    }
    pub fn rank(&mut self) -> Result<Vec<u8>> {
        let mut bytes = vec![0; self.header.width()];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    pub fn value(&mut self) -> Result<i8> {
        let mut b = [0];
        self.file.read_exact(&mut b)?;
        if b[0] == super::super::format::UNSOLVED {
            return Err("unsolved byte in worker result".into());
        }
        Ok(b[0] as i8)
    }
}
pub(in crate::positions) fn new_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?)
}
pub(in crate::positions) fn finish(file: &mut File, header: &Header) -> Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header.encode())?;
    file.sync_all()?;
    Ok(())
}
