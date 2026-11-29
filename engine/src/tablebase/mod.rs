//! Deterministic, chunked retrograde tables. This first backend indexes raw
//! fixed-popcount edge masks. It is a correctness and endgame-storage backend,
//! not a claim that a raw 2^60-state solve is economical.
mod builder;
pub mod index;
mod storage;

use crate::{BoardSize, Error};
pub use builder::{BuildLimits, BuildReport, BuildRequest, BuildStop, Builder};
pub use storage::{Database, Inspection, Probe, Reader, ReaderStats, ValueVerification};

pub const HEADER_BYTES: u64 = 64;
pub const DEFAULT_CHUNK_ENTRIES: u64 = 1 << 20;

#[derive(Clone, Debug)]
pub struct LayerPlan {
    pub remaining: u8,
    pub states: u64,
    pub chunks: u64,
    pub transitions: u128,
    pub bytes: u128,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub size: BoardSize,
    pub chunk_entries: u64,
    pub layers: Vec<LayerPlan>,
    pub states: u64,
    pub chunks: u64,
    pub transitions: u128,
    pub bytes: u128,
    /// Two adjacent payload layers; metadata and cache are additional.
    pub peak_layer_pair_bytes: u128,
}

pub(crate) fn validate_chunk_entries(entries: u64) -> Result<(), Error> {
    if !(16..=1 << 24).contains(&entries) || !entries.is_power_of_two() {
        return Err(Error(
            "tablebase chunk entries must be a power of two from 16 through 16777216".into(),
        ));
    }
    Ok(())
}

impl Plan {
    pub fn new(size: BoardSize, max_remaining: u8, chunk_entries: u64) -> Result<Self, Error> {
        validate_chunk_entries(chunk_entries)?;
        if max_remaining > size.edge_count() {
            return Err(Error("remaining-edge limit exceeds board size".into()));
        }
        let mut plan = Self {
            size,
            chunk_entries,
            layers: Vec::new(),
            states: 0,
            chunks: 0,
            transitions: 0,
            bytes: 0,
            peak_layer_pair_bytes: 0,
        };
        let mut previous = 0;
        for remaining in 0..=max_remaining {
            let states = index::combinations(size.edge_count(), remaining);
            let chunks = states.div_ceil(chunk_entries);
            let transitions = u128::from(states) * u128::from(remaining);
            let bytes = u128::from(states) + u128::from(chunks) * u128::from(HEADER_BYTES);
            plan.peak_layer_pair_bytes = plan
                .peak_layer_pair_bytes
                .max(previous + u128::from(states));
            previous = u128::from(states);
            plan.states += states;
            plan.chunks += chunks;
            plan.transitions += transitions;
            plan.bytes += bytes;
            plan.layers.push(LayerPlan {
                remaining,
                states,
                chunks,
                transitions,
                bytes,
            });
        }
        Ok(plan)
    }
}
