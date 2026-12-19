//! Shared row shape and carriers for the virtual catalog views (`pg_catalog`
//! and `information_schema`). Engine-side dispatch stays in the engine.
use cassie_core::types::Value;

pub mod empty;
pub mod timezones;

/// One virtual catalog row: column name and value pairs in column order.
pub type VirtualRow = Vec<(String, Value)>;

/// Builds the owned column layout of a lazily described virtual relation.
pub type SchemaFactory = fn() -> Vec<(String, cassie_core::types::DataType)>;
