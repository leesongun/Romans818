//! Immutable exact graph values with front-coded keys and an on-disk block index.
mod codec;
mod read;
pub mod sharded;
mod sort;
mod staging;
mod write;
pub(crate) use codec::Record;
pub(crate) use codec::{PartScope, Scope, partition};
pub(crate) use read::normal_form;
pub use read::{CacheStats, Pack, PackInfo, PackOpenLimits};
pub(crate) use sort::Sorter;
pub use sort::{SortLimits, SortStats};
pub(crate) use staging::{Scratch, Temporary, parent};
pub(crate) use write::PackWriter;
pub use write::{ExportOptions, PackReport};
