//! Shared request controls, query diagnostics, query results and cache state.
pub mod cache;
mod column;
pub mod controls;
mod diagnostic;
pub mod engine_support;
pub mod request;
pub mod result;
pub use column::{ColumnMeta, EnumColumn};
pub use diagnostic::{CassieErrorDescriptor, DiagnosticError};
pub use result::{native_result_text_bound, OwnedQueryRows, QueryResult, QueryResultBuilder};
#[cfg(test)]
mod tests;

#[cfg(test)]
mod enum_column_tests;
pub mod statement;
