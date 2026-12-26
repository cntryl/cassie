//! `array_remove` and `array_replace`.
use super::{held_value, invalid_call, same_element, QueryError, Value};
use crate::types::char_text::canonical_char_text;
use crate::types::SqlArray;

/// Whether an element is the one searched for. Elements of `CHAR` compare
/// without their trailing blanks, and a NULL finds a NULL.
fn matches(element: &Value, search: &Value, chars: bool) -> bool {
    match (element, search) {
        (Value::Null, Value::Null) => true,
        (Value::Null, _) | (_, Value::Null) => false,
        (Value::String(element), Value::String(search)) if chars => {
            canonical_char_text(element) == canonical_char_text(search)
        }
        _ => same_element(element, search),
    }
}

fn array(
    dimensions: Vec<crate::types::ArrayDimension>,
    elements: Vec<Value>,
) -> Result<Value, QueryError> {
    SqlArray::new(dimensions, elements)
        .map(Value::Array)
        .map_err(|error| cassie_runtime::CassieError::ArrayInput(error).into())
}

pub(super) fn remove(args: &[Value], chars: bool) -> Result<Value, QueryError> {
    let source = match args {
        [Value::Null, _] => return Ok(Value::Null),
        [Value::Array(source), _] => source,
        _ => return Err(invalid_call("array_remove")),
    };
    if source.dimensions().len() > 1 {
        return Err(cassie_runtime::CassieError::Unsupported(
            "removing elements from multidimensional arrays is not supported".to_owned(),
        )
        .into());
    }
    let search = held_value(source, &args[1])?;
    let elements = source
        .elements()
        .iter()
        .filter(|element| !matches(element, &search, chars))
        .cloned()
        .collect::<Vec<_>>();
    if elements.is_empty() {
        return Ok(Value::Array(SqlArray::empty()));
    }
    let mut dimensions = source.dimensions().to_vec();
    dimensions[0].length =
        i32::try_from(elements.len()).map_err(|_| invalid_call("array_remove"))?;
    array(dimensions, elements)
}

pub(super) fn replace(args: &[Value], chars: bool) -> Result<Value, QueryError> {
    let source = match args {
        [Value::Null, _, _] => return Ok(Value::Null),
        [Value::Array(source), _, _] => source,
        _ => return Err(invalid_call("array_replace")),
    };
    let search = held_value(source, &args[1])?;
    let replacement = held_value(source, &args[2])?;
    let elements = source
        .elements()
        .iter()
        .map(|element| {
            if matches(element, &search, chars) {
                replacement.as_ref().clone()
            } else {
                element.clone()
            }
        })
        .collect();
    array(source.dimensions().to_vec(), elements)
}
