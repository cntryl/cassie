//! Native Midge types used in concrete adapter operations and failure diagnostics.

#[doc(hidden)]
pub use cntryl_midge::{
    ConflictPolicy, DurabilityPolicy, MidgeError, OrderedScratchCancellation, OrderedScratchLimits,
    OrderedScratchReader, OrderedScratchWriter, Query, Transaction, TransactionMode, WriteOptions,
};
