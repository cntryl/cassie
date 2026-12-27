//! Runtime SQL array subscripting and slicing.
use super::{eval_scalar_with_context, EvalContext, Expr, QueryError, RowAccess, ScalarValue};
use crate::sql::ast::ArraySubscript;
use crate::types::{ArrayDimension, DataType, SqlArray, Value};

pub(super) fn evaluate<R: RowAccess + ?Sized>(
    row: &R,
    array_expr: &Expr,
    subscripts: &[ArraySubscript],
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    let value = eval_scalar_with_context(row, array_expr, context)?;
    if let (
        Expr::Cast {
            data_type: DataType::Name,
            ..
        },
        ScalarValue::Str(name),
        [ArraySubscript::Index(index)],
    ) = (array_expr, &value, subscripts)
    {
        let ScalarValue::Int(index) = eval_scalar_with_context(row, index, context)? else {
            return Ok(ScalarValue::Null);
        };
        return Ok(usize::try_from(index)
            .ok()
            .filter(|index| *index <= crate::types::name::MAX_NAME_BYTES)
            .map(|index| name.as_bytes().get(index).copied().unwrap_or_default())
            .map_or(ScalarValue::Null, |byte| {
                let text = match byte {
                    0 => String::new(),
                    1..=127 => char::from(byte).to_string(),
                    _ => format!("\\{byte:03o}"),
                };
                ScalarValue::Str(text)
            }));
    }
    if let ScalarValue::Json(document) = value {
        return evaluate_json(row, &document, subscripts, context);
    }
    let ScalarValue::Array(array) = value else {
        return Ok(ScalarValue::Null);
    };
    if subscripts
        .iter()
        .any(|subscript| matches!(subscript, ArraySubscript::Slice { .. }))
    {
        return evaluate_slice(row, &array, subscripts, context);
    }

    let mut indices = Vec::with_capacity(subscripts.len());
    for subscript in subscripts {
        let ArraySubscript::Index(expression) = subscript else {
            unreachable!("slice subscripts use the slice evaluator");
        };
        let ScalarValue::Int(index) = eval_scalar_with_context(row, expression, context)? else {
            return Ok(ScalarValue::Null);
        };
        let Ok(index) = i32::try_from(index) else {
            return Ok(ScalarValue::Null);
        };
        indices.push(index);
    }
    let Some(offset) = array.offset(&indices) else {
        return Ok(ScalarValue::Null);
    };
    Ok(value_to_scalar(array.elements()[offset].clone()))
}

fn evaluate_json<R: RowAccess + ?Sized>(
    row: &R,
    document: &str,
    subscripts: &[ArraySubscript],
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    if subscripts
        .iter()
        .any(|subscript| matches!(subscript, ArraySubscript::Slice { .. }))
    {
        return Ok(ScalarValue::Null);
    }
    let mut value: serde_json::Value = serde_json::from_str(document)
        .map_err(|_| QueryError::General("cannot decode JSONB subscript input".into()))?;
    for subscript in subscripts {
        let ArraySubscript::Index(index) = subscript else {
            unreachable!("JSONB slices return above");
        };
        let key = eval_scalar_with_context(row, index, context)?;
        value = match (value, key) {
            (serde_json::Value::Object(mut object), ScalarValue::Str(key)) => {
                match object.remove(&key) {
                    Some(value) => value,
                    None => return Ok(ScalarValue::Null),
                }
            }
            (serde_json::Value::Array(values), ScalarValue::Int(index)) => {
                let Some(index) = jsonb_array_index(values.len(), index) else {
                    return Ok(ScalarValue::Null);
                };
                match values.get(index) {
                    Some(value) => value.clone(),
                    None => return Ok(ScalarValue::Null),
                }
            }
            (serde_json::Value::Array(values), ScalarValue::Str(index)) => {
                let Ok(index) = index.trim().parse::<i64>() else {
                    return Ok(ScalarValue::Null);
                };
                let Some(index) = jsonb_array_index(values.len(), index) else {
                    return Ok(ScalarValue::Null);
                };
                match values.get(index) {
                    Some(value) => value.clone(),
                    None => return Ok(ScalarValue::Null),
                }
            }
            (serde_json::Value::Null, _) => serde_json::Value::Null,
            _ => return Ok(ScalarValue::Null),
        };
    }
    Ok(ScalarValue::Json(value.to_string()))
}

fn jsonb_array_index(length: usize, index: i64) -> Option<usize> {
    if index >= 0 {
        usize::try_from(index).ok().filter(|index| *index < length)
    } else {
        let distance = index
            .checked_neg()
            .and_then(|index| usize::try_from(index).ok())?;
        length.checked_sub(distance)
    }
}

fn evaluate_slice<R: RowAccess + ?Sized>(
    row: &R,
    array: &SqlArray,
    subscripts: &[ArraySubscript],
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    let mut ranges = Vec::with_capacity(array.dimensions().len().max(subscripts.len()));
    for (index, subscript) in subscripts.iter().enumerate() {
        let (min, max) = array
            .dimensions()
            .get(index)
            .copied()
            .map_or((1, 0), dimension_bounds);
        let (lower, upper) = match subscript {
            // Any slice makes a bare index an inclusive upper bound with lower bound one.
            ArraySubscript::Index(expression) => {
                (Some(1), slice_bound(row, Some(expression), max, context)?)
            }
            ArraySubscript::Slice { lower, upper } => (
                slice_bound(row, lower.as_ref(), min, context)?,
                slice_bound(row, upper.as_ref(), max, context)?,
            ),
        };
        let (Some(lower), Some(upper)) = (lower, upper) else {
            return Ok(ScalarValue::Null);
        };
        ranges.push((lower.max(min), upper.min(max)));
    }
    if ranges.iter().any(|(start, end)| start > end) {
        return Ok(ScalarValue::Array(SqlArray::empty()));
    }
    ranges.extend(
        array
            .dimensions()
            .iter()
            .skip(subscripts.len())
            .copied()
            .map(dimension_bounds),
    );
    let dimensions = ranges
        .iter()
        .map(|(start, end)| ArrayDimension {
            length: end - start + 1,
            lower_bound: 1,
        })
        .collect();
    let elements = array
        .elements()
        .iter()
        .enumerate()
        .filter(|(offset, _)| offset_in_slice(*offset, array.dimensions(), &ranges))
        .map(|(_, element)| element.clone())
        .collect();
    SqlArray::new(dimensions, elements)
        .map(ScalarValue::Array)
        .map_err(|message| cassie_runtime::CassieError::ArrayInput(message).into())
}

fn dimension_bounds(dimension: ArrayDimension) -> (i32, i32) {
    (
        dimension.lower_bound,
        dimension.lower_bound.saturating_add(dimension.length - 1),
    )
}

fn slice_bound<R: RowAccess + ?Sized>(
    row: &R,
    expression: Option<&Expr>,
    default: i32,
    context: EvalContext<'_>,
) -> Result<Option<i32>, QueryError> {
    let Some(expression) = expression else {
        return Ok(Some(default));
    };
    match eval_scalar_with_context(row, expression, context)? {
        ScalarValue::Int(value) => i32::try_from(value).map(Some).map_err(|_| {
            cassie_runtime::CassieError::ArrayInput("array subscript is out of range".to_string())
                .into()
        }),
        ScalarValue::Null => Ok(None),
        _ => Err(cassie_runtime::CassieError::ArrayInput(
            "array subscript must be an integer".to_string(),
        )
        .into()),
    }
}

fn offset_in_slice(
    mut offset: usize,
    dimensions: &[ArrayDimension],
    ranges: &[(i32, i32)],
) -> bool {
    dimensions
        .iter()
        .zip(ranges)
        .rev()
        .all(|(dimension, &(start, end))| {
            let length = usize::try_from(dimension.length).unwrap_or(1);
            let coordinate = dimension
                .lower_bound
                .saturating_add(i32::try_from(offset % length).unwrap_or(0));
            offset /= length;
            (start..=end).contains(&coordinate)
        })
}

fn value_to_scalar(value: Value) -> ScalarValue {
    match value {
        Value::Null => ScalarValue::Null,
        Value::Bool(value) => ScalarValue::Bool(value),
        Value::Int64(value) => ScalarValue::Int(value),
        Value::Float64(value) => ScalarValue::Float(value),
        Value::String(value) => ScalarValue::Str(value),
        Value::Json(value) => ScalarValue::Json(value.to_string()),
        Value::Typed(value) => ScalarValue::Typed(value),
        Value::Vector(value) => ScalarValue::Json(serde_json::json!(value.values).to_string()),
        Value::Array(value) => ScalarValue::Array(value),
    }
}
