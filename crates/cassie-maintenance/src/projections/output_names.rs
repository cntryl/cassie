//! Output column renaming for materialized projection definitions.

use cassie_core::types::Schema;
use std::collections::HashSet;

/// Applies a user-supplied output column list to a query schema.
///
/// An empty list leaves the schema unchanged.
///
/// # Errors
///
/// Returns a message when the list length differs from the query's column
/// count, or when a name repeats case-insensitively.
pub fn apply_column_names(schema: &mut Schema, column_names: &[String]) -> Result<(), String> {
    if column_names.is_empty() {
        return Ok(());
    }
    if column_names.len() != schema.fields.len() {
        return Err(format!(
            "materialized-view column list has {} names for {} query columns",
            column_names.len(),
            schema.fields.len()
        ));
    }
    let mut seen = HashSet::with_capacity(column_names.len());
    for (field, name) in schema.fields.iter_mut().zip(column_names) {
        let key = name.to_ascii_lowercase();
        if !seen.insert(key) {
            return Err(format!(
                "materialized-view column '{name}' specified more than once"
            ));
        }
        field.name.clone_from(name);
    }
    Ok(())
}
