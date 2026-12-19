//! Shared request controls, query diagnostics and owned query results.
mod column;
pub mod controls;
mod diagnostic;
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
