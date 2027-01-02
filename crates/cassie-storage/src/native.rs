//! Native Midge types used in concrete adapter operations and failure diagnostics.

#[doc(hidden)]
pub use cntryl_midge::{
    ConflictPolicy, MidgeError, OrderedScratchCancellation, OrderedScratchLimits,
    OrderedScratchReader, OrderedScratchWriter, Query, ResourceLimit, ResourceLimitReason,
    Transaction, TransactionMode, WriteOptions, WriteStall, WriteStallReason,
};
