//! Validation of enum labels in `CREATE TYPE ... AS ENUM` and `ALTER TYPE` (#827).

use cassie_core::types::enum_type::MAX_ENUM_LABEL_BYTES;
use cassie_runtime::{CassieError, DiagnosticError};

/// `42602` for a label longer than 63 bytes, as PostgreSQL reports it.
///
/// # Errors
///
/// Returns `42602` when `label` exceeds `MAX_ENUM_LABEL_BYTES` bytes.
pub fn validate_label(label: &str) -> Result<(), CassieError> {
    if label.len() <= MAX_ENUM_LABEL_BYTES {
        return Ok(());
    }
    Err(CassieError::from(
        DiagnosticError::new("42602", format!("invalid enum label \"{label}\"")).with_detail(
            format!("Labels must be {MAX_ENUM_LABEL_BYTES} bytes or less."),
        ),
    ))
}

/// Validates every label of `CREATE TYPE ... AS ENUM`: length first, then
/// uniqueness (`23505`, the violation of `pg_enum_typid_label_index`).
///
/// # Errors
///
/// Returns the first label or duplicate violation.
pub fn validate_labels(labels: &[String]) -> Result<(), CassieError> {
    for label in labels {
        validate_label(label)?;
    }
    for (index, label) in labels.iter().enumerate() {
        if labels[..index].contains(label) {
            return Err(CassieError::from(DiagnosticError::new(
                "23505",
                "duplicate key value violates unique constraint \"pg_enum_typid_label_index\"",
            )));
        }
    }
    Ok(())
}
