//! Shared request controls, query diagnostics, query results and cache state.
pub mod accounted;
pub mod backend_wait;
pub mod cache;
mod column;
pub mod controls;
mod diagnostic;
pub mod engine_support;
pub mod error;
pub mod memory;
pub mod request;
pub mod result;
pub use column::{ColumnMeta, ColumnOrigin, EnumColumn};
pub use diagnostic::{
    key_text, row_key_text, CassieErrorDescriptor, DiagnosticError, ViolatedConstraint,
};
pub use error::{
    error_class, CassieError, CatalogObjectKind, RetryableStorageError, StorageRetryKind,
};
pub use result::{native_result_text_bound, OwnedQueryRows, QueryResult, QueryResultBuilder};
#[cfg(test)]
mod tests;

#[cfg(test)]
mod enum_column_tests;
pub mod statement;
