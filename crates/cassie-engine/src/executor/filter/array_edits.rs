//! `array_remove` and `array_replace`.
use super::{
    check_interruption, held_value, invalid_call, same_element, QueryError, Value, CHECKED_ELEMENTS,
};
use crate::types::char_text::canonical_char_text;
use crate::types::SqlArray;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{mul, value_clone_bytes};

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

/// Every element can become a copy of the replacement, so each one is reserved
/// before it is copied.
pub(super) fn replace(
    args: &[Value],
    chars: bool,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    let source = match args {
        [Value::Null, _, _] => return Ok(Value::Null),
        [Value::Array(source), _, _] => source,
        _ => return Err(invalid_call("array_replace")),
    };
    let search = held_value(source, &args[1])?;
    let replacement = held_value(source, &args[2])?;
    let slots = mul(source.len(), std::mem::size_of::<Value>())?;
    let mut output = controls
        .map(|controls| controls.reserve_query_memory(slots))
        .transpose()?;
    let mut elements = Vec::with_capacity(source.len());
    for (index, element) in source.elements().iter().enumerate() {
        if index % CHECKED_ELEMENTS == 0 {
            check_interruption(controls)?;
        }
        let element = if matches(element, &search, chars) {
            replacement.as_ref()
        } else {
            element
        };
        let bytes = value_clone_bytes(element)?;
        if let Some(output) = output.as_mut().filter(|_| bytes > 0) {
            output.try_grow(bytes)?;
        }
        elements.push(element.clone());
    }
    array(source.dimensions().to_vec(), elements)
}
