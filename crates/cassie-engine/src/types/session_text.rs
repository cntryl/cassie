//! Text of a date or time value, read as the session of a statement reads it.

use cassie_core::types::array_value::format_text;
use cassie_core::types::extended::temporal::TemporalSession;
use cassie_core::types::stored_text::{follows_session, try_stored_text_in};
use cassie_core::types::{DataType, SqlArray, Value};
use cassie_runtime::CassieError;

/// The element type of an array of dates or times.
fn session_element(data_type: &DataType) -> Option<&DataType> {
    let mut element = data_type.flattened();
    if !matches!(element, DataType::Array(_)) {
        return None;
    }
    while let DataType::Array(inner) = element {
        element = inner.flattened();
    }
    follows_session(element).then_some(element)
}

fn text_elements(text: &str) -> Option<SqlArray> {
    super::array::parse_sql_text_array(text, &DataType::Text)
        .ok()?
        .into_sql_array(&DataType::Text)
        .ok()
}

/// The array that `text` spells, with each element in the form its type stores.
/// `None` when `data_type` is not an array of dates or times, or `text` is not
/// an array.
pub(crate) fn array_in_session(
    text: &str,
    data_type: &DataType,
    session: &TemporalSession,
) -> Option<Result<SqlArray, CassieError>> {
    let element_type = session_element(data_type)?;
    let mut array = text_elements(text)?;
    for element in array.elements_mut() {
        let Value::String(text) = &*element else {
            continue;
        };
        match try_stored_text_in(text, element_type, session) {
            Some(Ok(stored)) => *element = Value::String(stored),
            Some(Err(error)) => return Some(Err(CassieError::TypeInput(error))),
            None => return None,
        }
    }
    Some(Ok(array))
}

/// `text` in the form that a column of `data_type` stores, which every session
/// reads the same way. `None` when the session has no say in the type.
///
/// # Errors
///
/// Returns the input error when `session` cannot read `text`.
#[doc(hidden)]
pub fn text_in_session(
    text: &str,
    data_type: &DataType,
    session: &TemporalSession,
) -> Result<Option<String>, CassieError> {
    if follows_session(data_type) {
        return try_stored_text_in(text, data_type, session)
            .transpose()
            .map_err(CassieError::TypeInput);
    }
    let array = array_in_session(text, data_type, session).transpose()?;
    Ok(array.and_then(|array| format_text(&array, &DataType::Text)))
}

/// Whether a session decides how text of `data_type`, or of its elements, is
/// read.
#[doc(hidden)]
#[must_use]
pub fn is_read_by_session(data_type: &DataType) -> bool {
    follows_session(data_type) || session_element(data_type).is_some()
}
