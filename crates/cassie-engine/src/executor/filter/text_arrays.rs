//! Selected one-dimensional SQL TEXT[] input over the logical array carrier.
use super::{QueryError, ScalarValue};
use crate::types::{array::TextArrayError, DataType};
use cassie_runtime::CassieError;

pub(super) fn cast(
    value: &ScalarValue,
    element_type: &DataType,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    if let ScalarValue::Array(array) = value {
        if array.is_empty() {
            return Ok(value.clone());
        }
    }
    if let ScalarValue::Array(array) = value {
        return cast_elements(array, element_type, controls);
    }
    let ScalarValue::Str(input) = value else {
        return Err(QueryError::General(
            "cannot cast scalar value to ARRAY".into(),
        ));
    };
    let mut element_type = element_type;
    while let DataType::Array(inner) = element_type {
        element_type = inner;
    }
    // A date without a zone, or with its day first, is read as the session does.
    let in_session = crate::types::stored_text::follows_session(element_type);
    let input_type = if in_session {
        &DataType::Text
    } else {
        element_type
    };
    let parsed = crate::types::array::parse_sql_text_array(input, input_type).map_err(
        |error| -> QueryError {
            match error {
                TextArrayError::Invalid(message) => CassieError::ArrayInput(message).into(),
                TextArrayError::TypeInput(error) => CassieError::TypeInput(error).into(),
                TextArrayError::UnsupportedJsonDocumentNull => {
                    CassieError::Unsupported(error.to_string()).into()
                }
            }
        },
    )?;
    let array = parsed
        .into_sql_array(input_type)
        .map_err(|message| QueryError::from(CassieError::ArrayInput(message)))?;
    if in_session || matches!(element_type, DataType::Composite(_)) {
        // Each element is still text; its own cast converts it.
        return cast_elements(&array, element_type, controls);
    }
    Ok(ScalarValue::Array(array))
}

/// Converts every element of an existing array to the target element type,
/// preserving its dimensions and SQL NULL elements (`ARRAY[1.0]::real[]`).
fn cast_elements(
    array: &crate::types::SqlArray,
    element_type: &DataType,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let mut element_type = element_type;
    while let DataType::Array(inner) = element_type {
        element_type = inner;
    }
    let elements = array
        .elements()
        .iter()
        .map(|element| {
            super::cast_value_in(element, element_type, controls)
                .map(|cast| super::document_elements::of_cast(element_type, cast))
        })
        .collect::<Result<Vec<_>, _>>()?;
    crate::types::SqlArray::new(array.dimensions().to_vec(), elements)
        .map(ScalarValue::Array)
        .map_err(|message| CassieError::ArrayInput(message).into())
}
