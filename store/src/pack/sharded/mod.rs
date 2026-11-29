//! A catalog certifies a closed set of physical parts. Individual parts do not
//! assert dependency closure and cannot be opened as standalone graph packs.
mod codec;
mod read;
mod reuse;
mod sort;
mod write;
use crate::Result;
pub use read::{ShardCacheStats, ShardInfo, ShardOpenLimits, ShardVerification, ShardedPack};
pub(crate) use reuse::Base;
pub(crate) use sort::PartSorter;
pub(crate) use write::SetWriter;
pub use write::{ShardExportOptions, ShardReport};
