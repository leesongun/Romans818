use super::{Database, Reader, ReaderStats, index};
use crate::{Error, geometry::Geometry};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct BuildRequest {
    pub max_remaining: u8,
    /// Distributed workers process one layer at a time; the preceding layer
    /// must already exist. No background threads or processes are spawned.
    pub layer: Option<u8>,
    pub worker: u32,
    pub workers: u32,
    /// Chunk ordinal to resume from in an explicitly selected layer.
    pub start_chunk: u64,
}

impl BuildRequest {
    pub fn sequential(max_remaining: u8) -> Self {
        Self {
            max_remaining,
            layer: None,
            worker: 0,
            workers: 1,
            start_chunk: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BuildLimits {
    pub states: u64,
    pub chunks: u64,
    pub time: Option<Duration>,
    pub cancel: Option<Arc<AtomicBool>>,
}
impl Default for BuildLimits {
    fn default() -> Self {
        Self {
            states: 1 << 20,
            chunks: 64,
            time: Some(Duration::from_secs(60)),
            cancel: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildStop {
    Complete,
    StateBudget,
    ChunkBudget,
    TimeLimit,
    Cancelled,
}
impl std::fmt::Display for BuildStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Complete => "complete",
            Self::StateBudget => "state_budget",
            Self::ChunkBudget => "chunk_budget",
            Self::TimeLimit => "time_limit",
            Self::Cancelled => "cancelled",
        })
    }
}

#[derive(Clone, Debug)]
pub struct BuildReport {
    pub stopped: BuildStop,
    pub evaluated_states: u64,
    pub committed_states: u64,
    pub transitions: u128,
    pub built_chunks: u64,
    pub skipped_chunks: u64,
    pub next_layer: Option<u8>,
    pub next_chunk: Option<u64>,
    pub elapsed: Duration,
    pub reader: ReaderStats,
}

pub struct Builder {
    database: Database,
    reader: Reader,
    geometry: Geometry,
}

impl Builder {
    pub fn new(database: Database, cache_bytes: usize) -> Result<Self, Error> {
        let geometry = Geometry::new(database.size());
        let reader = Reader::new(database.clone(), cache_bytes)?;
        Ok(Self {
            database,
            reader,
            geometry,
        })
    }

    pub fn build(
        &mut self,
        request: BuildRequest,
        limits: BuildLimits,
    ) -> Result<BuildReport, Error> {
        self.database.layer_states(request.max_remaining)?;
        if request.workers == 0 || request.worker >= request.workers {
            return Err(Error(
                "worker index must be less than a nonzero worker count".into(),
            ));
        }
        if request.layer.is_none() && (request.workers != 1 || request.start_chunk != 0) {
            return Err(Error(
                "distributed workers and start_chunk require an explicit layer".into(),
            ));
        }
        if request
            .layer
            .is_some_and(|layer| layer > request.max_remaining)
        {
            return Err(Error("selected layer exceeds remaining-edge limit".into()));
        }
        self.reader.refresh()?;
        let started = Instant::now();
        let initial_stats = self.reader.stats();
        let mut report = BuildReport {
            stopped: BuildStop::Complete,
            evaluated_states: 0,
            committed_states: 0,
            transitions: 0,
            built_chunks: 0,
            skipped_chunks: 0,
            next_layer: None,
            next_chunk: None,
            elapsed: Duration::ZERO,
            reader: ReaderStats::default(),
        };
        let first = request.layer.unwrap_or(0);
        let last = request.layer.unwrap_or(request.max_remaining);
        'layers: for layer in first..=last {
            let states = self.database.layer_states(layer)?;
            let chunks = states.div_ceil(self.database.chunk_entries());
            if request.start_chunk > chunks {
                return Err(Error("start_chunk exceeds the selected layer".into()));
            }
            let mut chunk = request.start_chunk;
            let residue = chunk % u64::from(request.workers);
            chunk += (u64::from(request.worker) + u64::from(request.workers) - residue)
                % u64::from(request.workers);
            while chunk < chunks {
                report.next_layer = Some(layer);
                report.next_chunk = Some(chunk);
                if let Some(stop) = interrupt(&limits, started) {
                    report.stopped = stop;
                    break 'layers;
                }
                let start = chunk * self.database.chunk_entries();
                if self.database.read_chunk(layer, start)?.is_some() {
                    self.reader.note_layer(layer);
                    report.skipped_chunks += 1;
                    chunk += u64::from(request.workers);
                    continue;
                }
                let count = self.database.chunk_len(layer, start)?;
                if count > limits.states.saturating_sub(report.evaluated_states) {
                    report.stopped = BuildStop::StateBudget;
                    break 'layers;
                }
                if report.built_chunks >= limits.chunks {
                    report.stopped = BuildStop::ChunkBudget;
                    break 'layers;
                }
                let Some(payload) =
                    self.evaluate(layer, start, count, &limits, started, &mut report)?
                else {
                    break 'layers;
                };
                self.database.write_chunk(layer, start, &payload)?;
                self.reader.note_layer(layer);
                report.built_chunks += 1;
                report.committed_states += count;
                chunk += u64::from(request.workers);
            }
        }
        if report.stopped == BuildStop::Complete {
            report.next_layer = None;
            report.next_chunk = None;
        }
        report.elapsed = started.elapsed();
        let stats = self.reader.stats();
        report.reader = ReaderStats {
            cache_hits: stats.cache_hits - initial_stats.cache_hits,
            chunk_reads: stats.chunk_reads - initial_stats.chunk_reads,
            bytes_read: stats.bytes_read - initial_stats.bytes_read,
        };
        Ok(report)
    }

    fn evaluate(
        &mut self,
        layer: u8,
        start: u64,
        count: u64,
        limits: &BuildLimits,
        started: Instant,
        report: &mut BuildReport,
    ) -> Result<Option<Vec<u8>>, Error> {
        let mut remaining = index::unrank(self.database.size().edge_count(), layer, start)?;
        let mut payload = Vec::with_capacity(count as usize);
        for offset in 0..count {
            if offset % 256 == 0 {
                if let Some(stop) = interrupt(limits, started) {
                    report.stopped = stop;
                    return Ok(None);
                }
            }
            let drawn = self.geometry.all ^ remaining;
            let mut available = remaining;
            let mut best = if layer == 0 { 0 } else { i16::MIN };
            while available != 0 {
                let edge = available.trailing_zeros() as u8;
                available &= available - 1;
                let child = remaining & !(1 << edge);
                let rank = index::rank_unchecked(child);
                let value = self.reader.lookup_rank(layer - 1, rank)?.ok_or_else(|| Error(format!(
                    "missing tablebase dependency: layer {}, rank {rank}; complete the preceding layer before starting this task", layer - 1)))?;
                let captured = i16::from(self.geometry.captures(drawn, edge));
                best = best.max(if captured > 0 {
                    captured + i16::from(value)
                } else {
                    -i16::from(value)
                });
                report.transitions += 1;
            }
            if !(-25..=25).contains(&best) {
                return Err(Error(
                    "retrograde recurrence produced an out-of-range score".into(),
                ));
            }
            payload.push(best as i8 as u8);
            report.evaluated_states += 1;
            if offset + 1 < count {
                remaining = index::next(remaining);
            }
        }
        Ok(Some(payload))
    }
}

fn interrupt(limits: &BuildLimits, started: Instant) -> Option<BuildStop> {
    if limits
        .cancel
        .as_ref()
        .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    {
        Some(BuildStop::Cancelled)
    } else if limits.time.is_some_and(|time| started.elapsed() >= time) {
        Some(BuildStop::TimeLimit)
    } else {
        None
    }
}
