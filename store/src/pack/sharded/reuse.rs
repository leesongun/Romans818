use super::{codec::*, *};
use crate::{format::Config, solve::Control};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::Instant,
};

pub(crate) struct Base {
    pub(super) file: BufReader<File>,
    pub(super) header: Catalog,
}
#[derive(Default)]
pub(super) struct Summary {
    pub states: u64,
    pub parts: u64,
    pub blocks: u64,
    pub bytes: u64,
    pub max_part_states: u64,
    pub max_part_bytes: u64,
    pub coins: u8,
    pub edges: u8,
}
impl Base {
    pub fn open(
        path: &Path,
        config: &Config,
        hash_bits: u8,
        edge_bound: u8,
        options: &ShardExportOptions,
    ) -> Result<Self> {
        let mut file = File::open(path)?;
        let mut bytes = [0; HEADER];
        file.read_exact(&mut bytes)?;
        let header = Catalog::decode(bytes, file.metadata()?.len(), config.branches)?;
        if &header.config != config
            || header.hash_bits != hash_bits
            || header.bits != options.partition_bits
            || header.block_entries != options.pack.block_entries
            || header.edge_bound > edge_bound
        {
            return Err("incremental catalog identity/layout mismatch or decreasing edge bound; replace it explicitly to rebuild".into());
        }
        let checked = ShardedPack::open(
            path,
            ShardOpenLimits {
                cache_bytes: 1 << 20,
                canonical_branches: config.branches,
                open_parts: 1,
            },
        )?;
        if checked.header.encode() != header.encode() {
            return Err("base catalog changed while opening".into());
        }
        Ok(Self {
            file: BufReader::new(file),
            header,
        })
    }
    pub fn bound(&self) -> u8 {
        self.header.edge_bound
    }
    pub fn states(&self) -> u64 {
        self.header.states
    }
    pub(super) fn unchanged(&self, path: &Path) -> Result<()> {
        let mut file = File::open(path)?;
        let mut bytes = [0; HEADER];
        file.read_exact(&mut bytes)?;
        if bytes != self.header.encode() || file.metadata()?.len() != self.header.catalog_bytes() {
            return Err("incremental base catalog was replaced by another publisher".into());
        }
        Ok(())
    }
    pub(super) fn scan(
        &mut self,
        control: &mut Control<'_>,
        mut visit: impl FnMut(u64, Descriptor) -> Result<()>,
    ) -> Result<Summary> {
        self.file.seek(SeekFrom::Start(HEADER as u64))?;
        let mut summary = Summary::default();
        for slot in 0..self.header.slots() {
            if !control.check() {
                return Err(format!("catalog copy stopped: {}", control.stopped.unwrap()).into());
            }
            let mut encoded = [0; 64];
            self.file.read_exact(&mut encoded)?;
            let Some(d) = Descriptor::decode(encoded, &self.header, slot)? else {
                continue;
            };
            summary.states = summary
                .states
                .checked_add(d.states)
                .ok_or("base state count overflow")?;
            summary.parts += 1;
            summary.blocks = summary
                .blocks
                .checked_add(d.blocks)
                .ok_or("base block count overflow")?;
            summary.bytes = summary
                .bytes
                .checked_add(d.bytes)
                .ok_or("base data size overflow")?;
            summary.max_part_states = summary.max_part_states.max(d.states);
            summary.max_part_bytes = summary.max_part_bytes.max(d.bytes);
            summary.coins = summary.coins.max(d.max_coins);
            summary.edges = summary.edges.max(d.max_edges);
            visit(slot, d)?;
        }
        if summary.states != self.header.states
            || summary.parts != self.header.parts
            || summary.bytes.checked_add(self.header.catalog_bytes())
                != Some(self.header.artifact_bytes)
            || summary.coins != self.header.max_coins
            || summary.edges != self.header.max_edges
        {
            return Err("base catalog descriptor coverage/counts mismatch".into());
        }
        Ok(summary)
    }
    pub fn noop_report(
        mut self,
        control: &mut Control<'_>,
        started: Instant,
    ) -> Result<ShardReport> {
        let s = self.scan(control, |_, _| Ok(()))?;
        Ok(ShardReport {
            catalog_version: self.header.version,
            states: s.states,
            parts: s.parts,
            blocks: s.blocks,
            file_bytes: self.header.artifact_bytes,
            reused_states: s.states,
            reused_parts: s.parts,
            reused_file_bytes: self.header.artifact_bytes,
            max_part_states: s.max_part_states,
            max_part_bytes: s.max_part_bytes,
            source_root_covered: self.header.source_root_covered,
            elapsed: started.elapsed(),
            ..Default::default()
        })
    }
}
