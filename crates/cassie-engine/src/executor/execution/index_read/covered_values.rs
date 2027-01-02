//! Columns whose value an index entry cannot give back.
//!
//! An entry holds a JSON number that is no 64-bit integer as a 64-bit float, so
//! the numbers of a JSON document can lose digits there. Such a column comes
//! from the row, also with an index that has it as a key or an included column.

use super::{expression_index_read_spec, projected_read, Cassie, LogicalPlan};
use crate::types::DataType;

impl Cassie {
    /// Whether a query covered by an index still has to read the rows.
    pub(crate) fn covered_read_needs_rows(&self, plan: &LogicalPlan) -> bool {
        projected_read::projected_filtered_read_spec(plan)
            .or_else(|| expression_index_read_spec(plan))
            .is_some_and(|read| rounds_any(self, &read.collection, &read.scan_fields))
    }
}

/// Whether an index entry can hold another number than the row in one of
/// `fields` of `collection`. A column of unknown type may be such a one.
pub(super) fn rounds_any(cassie: &Cassie, collection: &str, fields: &[String]) -> bool {
    fields
        .iter()
        .filter(|field| !projected_read::is_row_id_column(field))
        .any(|field| {
            cassie
                .catalog
                .field_type(collection, field)
                .is_none_or(|data_type| holds_json(&data_type))
        })
}

fn holds_json(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Json | DataType::Jsonb => true,
        DataType::Array(element) => holds_json(element),
        DataType::Composite(descriptor) => descriptor
            .fields
            .iter()
            .any(|field| holds_json(&field.data_type)),
        _ => false,
    }
}
