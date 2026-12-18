//! `HEADER MATCH` validation with PostgreSQL's diagnostics.

use super::{CopyColumn, CopyHeaderMode, CopyOperationError};
use cassie_runtime::DiagnosticError;

#[cfg(test)]
#[path = "header_tests.rs"]
mod tests;

fn expected_name(column: &CopyColumn) -> &str {
    match column {
        CopyColumn::Field(field) => field.name.as_str(),
        CopyColumn::RowId => "id",
    }
}

pub(super) fn validate_header(
    columns: &[CopyColumn],
    mode: CopyHeaderMode,
    rows: &[Vec<Option<String>>],
) -> Result<(), CopyOperationError> {
    if mode != CopyHeaderMode::Match {
        return Ok(());
    }
    let Some(header) = rows.first() else {
        return Ok(());
    };
    if header.len() != columns.len() {
        return Err(DiagnosticError::new(
            "22P04",
            format!(
                "wrong number of fields in header line: got {}, expected {}",
                header.len(),
                columns.len()
            ),
        )
        .into());
    }
    for (index, (found, column)) in header.iter().zip(columns).enumerate() {
        let expected = expected_name(column);
        if found.as_deref() != Some(expected) {
            return Err(DiagnosticError::new(
                "22P04",
                format!(
                    "column name mismatch in header line field {}: got {}, expected \"{expected}\"",
                    index + 1,
                    found
                        .as_deref()
                        .map_or_else(|| "null".to_owned(), |name| format!("\"{name}\""))
                ),
            )
            .into());
        }
    }
    Ok(())
}
