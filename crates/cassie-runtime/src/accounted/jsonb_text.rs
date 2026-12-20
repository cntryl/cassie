//! Query-controlled canonical JSONB text built on the accounted JSON arena.

use crate::controls::{ExecutionSettings, QueryExecutionControls};
use crate::CassieError;
use cassie_core::types::extended::TypeInputError;

/// Canonicalizes JSONB text under default execution settings.
///
/// # Errors
/// Returns the JSONB input error for invalid or unsupported text.
#[doc(hidden)]
pub fn canonical(input: &str) -> Result<String, TypeInputError> {
    canonical_with_controls(input, None).map_err(|error| match error {
        CassieError::TypeInput(error) => error,
        error => TypeInputError::new("54000", error.to_string()),
    })
}

/// Canonicalizes JSONB text under the supplied query controls, or defaults when absent.
///
/// # Errors
/// Returns the JSONB input error, a resource-control error, or cancellation.
///
/// # Panics
/// Panics only if both supplied controls and local default controls are unexpectedly absent.
pub fn canonical_with_controls(
    input: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<String, CassieError> {
    let local_controls = controls.is_none().then(|| {
        QueryExecutionControls::from_limits(ExecutionSettings::default(), std::time::Instant::now())
    });
    let controls = controls
        .or(local_controls.as_ref())
        .expect("canonical controls");
    let output = crate::accounted::json_arena::canonical_jsonb_text(input.as_bytes(), controls)
        .map_err(|error| match error {
            crate::accounted::json_arena::JsonbTextError::Invalid => {
                CassieError::TypeInput(invalid_json_detail(input))
            }
            crate::accounted::json_arena::JsonbTextError::NumericOverflow => {
                CassieError::TypeInput(TypeInputError::new(
                    "22003",
                    "value overflows numeric format".into(),
                ))
            }
            crate::accounted::json_arena::JsonbTextError::Nul => {
                CassieError::TypeInput(TypeInputError::new(
                    "22P05",
                    "unsupported Unicode escape sequence: \\u0000".into(),
                ))
            }
            crate::accounted::json_arena::JsonbTextError::Control(error) => error,
        })?;
    let (text, memory) = output.into_parts();
    drop(memory);
    Ok(text)
}

fn invalid_json_detail(input: &str) -> TypeInputError {
    TypeInputError::new(
        "22P02",
        format!(
            "invalid input syntax for type jsonb: {}",
            crate::accounted::json_arena::syntax_error(input.as_bytes())
        ),
    )
}
