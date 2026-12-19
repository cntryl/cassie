//! Width rules for the source rows of an INSERT, before target fields are chosen.

use cassie_catalog::CollectionSchema;
use cassie_sql::ast::{InsertSource, InsertStatement, SelectItem};

use crate::InsertValue;

/// The column count an INSERT source supplies: the first VALUES row, or for a
/// `SELECT` the projected width, where a bare wildcard means the whole schema.
#[must_use]
pub fn insert_source_width<A>(statement: &InsertStatement<A>, schema: &CollectionSchema) -> usize {
    match &statement.source {
        InsertSource::Values(rows) => rows.first().map_or(0, Vec::len),
        InsertSource::Select(select) => {
            if matches!(select.projection.as_slice(), [SelectItem::Wildcard]) {
                schema.fields.len()
            } else {
                select.projection.len()
            }
        }
    }
}

/// Require every source row to supply exactly `target_field_count` cells.
///
/// # Errors
/// Returns the counts-mismatch message for the first row whose width differs.
pub fn validate_insert_source_rows(
    source_rows: &[Vec<InsertValue>],
    target_field_count: usize,
) -> Result<(), String> {
    for row in source_rows {
        if row.len() != target_field_count {
            return Err(format!(
                "INSERT column/value counts mismatch: {} columns, {} values",
                target_field_count,
                row.len()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_insert_source_rows;
    use crate::InsertValue;

    #[test]
    fn should_report_the_counts_mismatch_for_the_first_short_row() {
        // Arrange
        let rows = vec![
            vec![InsertValue::Default, InsertValue::Default],
            vec![InsertValue::Default],
        ];

        // Act
        let result = validate_insert_source_rows(&rows, 2);

        // Assert
        assert_eq!(
            result,
            Err("INSERT column/value counts mismatch: 2 columns, 1 values".to_owned())
        );
    }
}
