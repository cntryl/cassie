//! Private SQL-to-JSON conversion shared by scalar builders and collections.
use crate::executor::QueryError;
use crate::types::extended::ExtendedType;
use crate::types::typed::TypedValue;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul, serialized_json_bytes};
use cassie_runtime::CassieError;

mod arrays;

#[cfg(test)]
#[path = "json_construction/array_tests.rs"]
mod array_tests;

pub(super) fn bound(
    value: &Value,
    kind: Option<&DataType>,
    binary: bool,
) -> Result<usize, CassieError> {
    match value {
        Value::String(text) if document_type(kind) => {
            if binary {
                crate::types::jsonb::input_text_len(text).map_err(CassieError::TypeInput)
            } else {
                Ok(text.len())
            }
        }
        Value::String(text) => add(mul(text.len(), 6)?, 2),
        Value::Json(value) if binary || kind == Some(&DataType::Jsonb) => {
            crate::types::jsonb::text_len(value).map_err(CassieError::TypeInput)
        }
        Value::Json(value) => serialized_json_bytes(value),
        Value::Typed(TypedValue::Numeric(crate::types::extended::numeric::Numeric::Finite {
            mantissa,
            scale,
        })) => add(
            add(
                usize::try_from(mantissa.bits())
                    .unwrap_or(usize::MAX)
                    .max(1),
                *scale as usize,
            )?,
            5,
        ),
        Value::Typed(TypedValue::Record(record)) => record
            .descriptor()
            .fields
            .iter()
            .zip(record.fields())
            .try_fold(2, |bytes, (field, value)| {
                let name = add(mul(field.name.len(), 6)?, 4)?;
                add(
                    add(bytes, name)?,
                    bound(value, Some(&field.data_type), binary)?,
                )
            }),
        Value::Typed(value) => add(mul(value.heap_bytes(), 8)?, 128),
        Value::Array(array) => arrays::bound(array, kind, binary),
        Value::Vector(value) => add(mul(value.values.len(), 64)?, 2),
        Value::Null | Value::Bool(_) => Ok(5),
        Value::Int64(_) => Ok(20),
        Value::Float64(_) => Ok(64),
    }
}

/// Request-aware admission walks native array elements before encoding allocates.
pub(super) fn bound_controlled(
    value: &Value,
    kind: Option<&DataType>,
    binary: bool,
    controls: Option<&QueryExecutionControls>,
) -> Result<usize, CassieError> {
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    match value {
        Value::Array(array) => arrays::bound_controlled(array, kind, binary, controls),
        _ => bound(value, kind, binary),
    }
}

/// Whether text of this type is a timestamp without a zone, as an array holds it.
fn is_timestamp(kind: Option<&DataType>) -> bool {
    matches!(
        kind.map(DataType::flattened),
        Some(DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }))
    )
}

fn document_type(kind: Option<&DataType>) -> bool {
    matches!(
        kind,
        Some(DataType::Json | DataType::Jsonb | DataType::Array(_))
    )
}

pub(super) fn encode(
    value: &Value,
    kind: Option<&DataType>,
    controls: Option<&QueryExecutionControls>,
) -> Result<String, QueryError> {
    match value {
        Value::String(text) if document_type(kind) => Ok(text.clone()),
        Value::String(text) if is_timestamp(kind) => {
            let timestamp = ExtendedType::Timestamp { precision: None }
                .parse_text(text)
                .map_err(CassieError::TypeInput)?;
            quote(&typed_value_text(&timestamp, controls))
        }
        Value::String(text) => quote(text),
        Value::Json(value) if kind == Some(&DataType::Jsonb) => crate::types::jsonb::format(value)
            .map_err(CassieError::TypeInput)
            .map_err(Into::into),
        Value::Json(value) => Ok(value.to_string()),
        Value::Array(value) => arrays::encode(value, kind, controls),
        Value::Null => Ok("null".into()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Int64(value) => Ok(value.to_string()),
        Value::Float64(value) => floating(*value),
        Value::Typed(TypedValue::Numeric(value)) => {
            let text = value.to_string();
            if matches!(
                value,
                crate::types::extended::numeric::Numeric::Finite { .. }
            ) {
                Ok(text)
            } else {
                quote(&text)
            }
        }
        Value::Typed(TypedValue::Real(value)) => {
            let text = crate::types::extended::real::format_text(*value);
            if value.is_finite() {
                Ok(text)
            } else {
                quote(&text)
            }
        }
        Value::Typed(TypedValue::Record(record)) => record_object(record, ",", controls),
        Value::Typed(value) => quote(&typed_value_text(value, controls)),
        Value::Vector(value) => {
            let text = serde_json::to_string(&value.values)
                .map_err(|error| QueryError::General(error.to_string()))?;
            quote(&text)
        }
    }
}

fn typed_value_text(value: &TypedValue, controls: Option<&QueryExecutionControls>) -> String {
    let session = crate::executor::filter::temporal::session_of(controls);
    match value {
        TypedValue::Timestamp(value) => {
            crate::types::extended::temporal::encode::format_json_timestamp(*value, &session, false)
        }
        TypedValue::TimestampTz(value) => {
            crate::types::extended::temporal::encode::format_json_timestamp(*value, &session, true)
        }
        TypedValue::Date(_) => {
            let mut iso = (*session).clone();
            iso.date_output = crate::types::extended::temporal::session::DateOutput::Iso;
            value.text_in(&iso)
        }
        _ => value.text_in(&session),
    }
}

pub(super) fn key(
    value: &Value,
    kind: Option<&DataType>,
    controls: Option<&QueryExecutionControls>,
) -> Result<String, QueryError> {
    if matches!(value, Value::Null | Value::Json(_))
        || document_type(kind)
        || matches!(value, Value::Vector(_))
    {
        return Err(CassieError::InvalidParameterValue(
            "JSON object keys must be non-NULL scalar values".into(),
        )
        .into());
    }
    let text = scalar_key_text(value, controls)
        .expect("document and non-scalar JSON object keys are rejected above");
    quote(&text)
}

pub(super) fn scalar_key_text(
    value: &Value,
    controls: Option<&QueryExecutionControls>,
) -> Option<String> {
    Some(match value {
        Value::String(text) => text.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Int64(value) => value.to_string(),
        Value::Float64(value) => crate::types::float_text::format(*value),
        Value::Typed(value) => {
            value.text_in(&crate::executor::filter::temporal::session_of(controls))
        }
        Value::Null | Value::Json(_) | Value::Array(_) | Value::Vector(_) => return None,
    })
}

pub(super) fn workspace_bytes(bytes: usize) -> Result<usize, CassieError> {
    add(
        cassie_runtime::accounted::json::serialized_decode_bytes(bytes)?,
        mul(bytes.max(8), 8)?,
    )
}

pub(super) fn reserve(
    controls: Option<&QueryExecutionControls>,
    bytes: usize,
) -> Result<Option<QueryMemoryReservation>, QueryError> {
    check(controls)?;
    let bytes = workspace_bytes(bytes)?;
    controls
        .map(|controls| controls.reserve_query_memory(bytes))
        .transpose()
        .map_err(Into::into)
}

pub(super) fn finish(
    document: String,
    binary: bool,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    check(controls)?;
    let document = if binary {
        crate::types::jsonb::canonical_with_controls(&document, controls)?
    } else {
        document
    };
    check(controls)?;
    Ok(Value::String(document))
}

pub(super) fn check(controls: Option<&QueryExecutionControls>) -> Result<(), QueryError> {
    controls.map_or(Ok(()), |controls| {
        controls.check_interruption().map_err(Into::into)
    })
}

fn floating(value: f64) -> Result<String, QueryError> {
    let text = crate::types::float_text::format(value);
    if value.is_finite() {
        Ok(text)
    } else {
        quote(&text)
    }
}

/// A record as a JSON object keyed by its field names; `separator` joins the
/// fields (`row_to_json(..., true)` puts each field on its own line).
pub(super) fn record_object(
    record: &crate::types::RecordValue,
    separator: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<String, QueryError> {
    let mut object = String::from("{");
    for (index, (field, value)) in record
        .descriptor()
        .fields
        .iter()
        .zip(record.fields())
        .enumerate()
    {
        if let Some(controls) = controls {
            controls.check_interruption()?;
        }
        if index > 0 {
            object.push_str(separator);
        }
        object.push_str(&quote(&field.name)?);
        object.push(':');
        object.push_str(&encode(value, Some(&field.data_type), controls)?);
    }
    object.push('}');
    Ok(object)
}

fn quote(text: &str) -> Result<String, QueryError> {
    serde_json::to_string(text).map_err(|error| QueryError::General(error.to_string()))
}

/// Temporary expression-type lookup and the retained argument type descriptor.
pub(super) fn typing_bytes<R: crate::executor::batch::RowAccess + ?Sized>(
    row: &R,
    expr: &crate::sql::ast::Expr,
    functions: &std::collections::HashMap<String, crate::catalog::FunctionMeta>,
) -> Result<usize, CassieError> {
    use crate::sql::ast::Expr;
    let mut bytes = 4 * std::mem::size_of::<DataType>();
    let descriptor = match expr {
        Expr::Column(name) => {
            bytes = add(bytes, mul(name.len(), 4)?)?;
            row.column_type(name)
        }
        Expr::Cast { data_type, .. } => Some(data_type),
        Expr::Subquery(subquery) => subquery.data_type.as_ref(),
        Expr::Function(function) => {
            bytes = add(bytes, mul(function.name.len(), 4)?)?;
            functions
                .get(&function.name)
                .map(|metadata| &metadata.return_type)
        }
        _ => None,
    };
    if let Some(kind) = descriptor {
        bytes = add(
            bytes,
            mul(
                cassie_runtime::memory::retained::data_type_clone_bytes(kind)?,
                4,
            )?,
        )?;
    }
    expr.try_visit_children(|child| {
        bytes = add(bytes, typing_bytes(row, child, functions)?)?;
        Ok::<_, CassieError>(())
    })?;
    Ok(bytes)
}

#[cfg(test)]
mod numeric_boundary_tests;
