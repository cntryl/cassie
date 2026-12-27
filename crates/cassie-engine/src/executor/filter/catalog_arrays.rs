//! The arrays behind `generate_subscripts`, `information_schema._pg_expandarray` and
//! the vector columns of the catalogs.
use super::{invalid_call, QueryError, Value};
use crate::types::composite::{value_data_type, CompositeType};
use crate::types::typed::TypedValue;
use crate::types::{ArrayDimension, RecordValue, SqlArray};

fn array(elements: Vec<Value>, function: &str) -> Result<Value, QueryError> {
    SqlArray::from_elements(elements)
        .map(Value::Array)
        .map_err(|_| invalid_call(function))
}

/// The subscripts of one dimension; none for a dimension that the array lacks.
pub(super) fn subscripts(args: &[Value]) -> Result<Value, QueryError> {
    let name = "generate_subscripts";
    let (source, dimension, is_reversed) = match args {
        [source, dimension] => (source, dimension, false),
        [source, dimension, Value::Bool(reverse)] => (source, dimension, *reverse),
        [_, _, Value::Null] => return Ok(Value::Null),
        _ => return Err(invalid_call(name)),
    };
    let (Value::Array(source), Value::Int64(dimension)) = (source, dimension) else {
        return if source.is_null() || dimension.is_null() {
            Ok(Value::Null)
        } else {
            Err(invalid_call(name))
        };
    };
    let found = usize::try_from(*dimension)
        .ok()
        .and_then(|dimension| dimension.checked_sub(1))
        .and_then(|index| source.dimensions().get(index));
    let Some(ArrayDimension {
        length,
        lower_bound,
    }) = found
    else {
        return array(Vec::new(), name);
    };
    let first = i64::from(*lower_bound);
    let mut listed = (first..first + i64::from(*length))
        .map(Value::Int64)
        .collect::<Vec<_>>();
    if is_reversed {
        listed.reverse();
    }
    array(listed, name)
}

/// Each element of an array with its position, which counts from 1.
pub(super) fn expand(args: &[Value]) -> Result<Value, QueryError> {
    let name = "information_schema._pg_expandarray";
    let source = match args {
        [Value::Array(source)] => source,
        [Value::Null] => return Ok(Value::Null),
        _ => return Err(invalid_call(name)),
    };
    let rows = source
        .elements()
        .iter()
        .zip(1_i64..)
        .map(|(element, position)| {
            Value::Typed(TypedValue::Record(RecordValue::of_columns(
                vec![element.clone(), Value::Int64(position)],
                CompositeType::numbered_element(value_data_type(element)).fields,
            )))
        })
        .collect();
    array(rows, name)
}

/// The numbers in the text of an `int2vector` or `oidvector`, whose subscripts
/// count from 0.
pub(super) fn vector(args: &[Value]) -> Result<Value, QueryError> {
    let name = "int2vector";
    let text = match args {
        [Value::String(text)] => text,
        [Value::Null] => return Ok(Value::Null),
        _ => return Err(invalid_call(name)),
    };
    let elements = text
        .split_whitespace()
        .map(|number| number.parse().map(Value::Int64))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid_call(name))?;
    if elements.is_empty() {
        return array(elements, name);
    }
    let dimension = ArrayDimension {
        length: i32::try_from(elements.len()).map_err(|_| invalid_call(name))?,
        lower_bound: 0,
    };
    SqlArray::new(vec![dimension], elements)
        .map(Value::Array)
        .map_err(|_| invalid_call(name))
}
