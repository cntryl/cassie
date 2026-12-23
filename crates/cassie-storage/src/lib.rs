//! Cassie's direct Midge storage adapter and persisted codecs.

mod error;

pub use error::StorageCodecError;

pub mod adapter;
pub mod cardinality;
pub mod column_batch_format_v1;
pub mod key_codec;
pub mod native;
pub mod operation_stats;
pub mod row_blob;
pub mod runtime_error;
pub mod runtime_feedback;
pub use adapter::error::StorageError;
mod catalog;
pub(crate) use cassie_vector::{self as vector, types as embeddings};

#[cfg(test)]
#[path = "benchmark_tests.rs"]
mod benchmark_tests;

mod scalar_index;
pub use scalar_index::{
    evaluate_expression_index_values, ScalarExpressionEvaluationError, ScalarExpressionEvaluator,
    StoredRow,
};

#[cfg(test)]
#[path = "scalar_index_tests.rs"]
mod scalar_index_tests;
