//! Shared query diagnostics and result metadata.
mod column;
pub mod controls;
mod diagnostic;
pub use column::{ColumnMeta, EnumColumn};
pub use diagnostic::{CassieErrorDescriptor, DiagnosticError};
#[cfg(test)]
mod tests;

#[cfg(test)]
mod enum_column_tests;
pub mod statement;
