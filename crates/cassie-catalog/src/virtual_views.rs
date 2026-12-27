//! Shared row shape and carriers for the virtual catalog views (`pg_catalog`
//! and `information_schema`). Engine-side dispatch stays in the engine.
use cassie_core::types::{ColumnName, Value};

pub mod completion;
pub mod consistency;
pub mod dependencies;
pub mod empty;
pub mod extension_dependencies;
pub mod extensions;
pub mod keywords;
pub mod pg;
pub mod procedures;
pub mod projections;
pub mod relations;
pub mod repair;
pub mod row;
pub mod sequences;
pub mod shared_dependencies;
pub mod statistics;
pub mod storage;
pub mod timezones;

/// One virtual catalog row: column name and value pairs in column order.
pub type VirtualRow = Vec<(ColumnName, Value)>;

/// Builds the owned column layout of a lazily described virtual relation.
pub type SchemaFactory = fn() -> Vec<(String, cassie_core::types::DataType)>;
