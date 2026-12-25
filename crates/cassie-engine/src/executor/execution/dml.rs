use super::dml_referential_actions;
use super::{
    aggregate, batch, check_timeout, command_output, execute_plan, exists_projection, filter,
    projection, scan, settle_batches, BatchRow, Cassie, CassieSession, CollectionSchema,
    CteContext, DataType, ExistsResolutionContext, Expr, FieldMeta, FunctionMeta, HashMap,
    InsertSource, LogicalPlan, QueryError, QuerySource, SelectItem, Value,
};
use crate::types::row_identity::ROW_IDENTITY_COLUMN;
use crate::types::SqlArray;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::ColumnMeta;

#[path = "dml_assigned_casts.rs"]
mod dml_assigned_casts;
#[path = "dml_delete.rs"]
mod dml_delete;
#[path = "dml_insert.rs"]
mod dml_insert;
#[path = "dml_joined.rs"]
mod dml_joined;
#[path = "dml_joined_update.rs"]
mod dml_joined_update;
#[path = "dml_keyed_rows.rs"]
mod dml_keyed_rows;
#[path = "dml_merge.rs"]
mod dml_merge;
#[path = "dml_missing_row.rs"]
mod dml_missing_row;
#[path = "dml_returning.rs"]
mod dml_returning;
#[cfg(test)]
#[path = "dml_returning_tests.rs"]
mod dml_returning_tests;
#[path = "dml_row_claims.rs"]
mod dml_row_claims;
#[path = "dml_row_subquery.rs"]
mod dml_row_subquery;
#[path = "dml_subqueries.rs"]
mod dml_subqueries;
#[path = "dml_table_routines.rs"]
mod dml_table_routines;
#[path = "dml_text_assignment.rs"]
mod dml_text_assignment;
#[path = "dml_truncate.rs"]
mod dml_truncate;
#[path = "dml_update.rs"]
mod dml_update;
#[path = "identity_insert.rs"]
mod identity_insert;

pub(super) use dml_delete::execute_delete;
pub(super) use dml_insert::{
    execute_insert, execute_prepared_insert, prepare_waiting_insert, WaitingInsert,
};
pub(crate) use dml_insert::{repeatable_conflict_failure, resolve_transaction_conflict_intents};
pub(crate) use dml_joined::joined_returning_schema;
pub(super) use dml_joined::ExecutionScope;
pub(crate) use dml_joined_update::{delete_is_joined, update_is_joined};
pub(super) use dml_merge::execute_merge;
use dml_returning::ReturningRows;
pub(super) use dml_row_claims::{admit_delete_rows, admit_merge_rows};
pub(super) use dml_row_claims::{RowClaim, RowMutation, RowWaitContext, TemporaryOwner};
pub(super) use dml_truncate::execute_truncate;
pub(super) use dml_update::admit_update_rows;
pub(super) use dml_update::execute_update;

const NON_FINITE_WRITE_VALUE_ERROR: &str = "stored float values must be finite";

fn value_to_json(value: &Value) -> Result<serde_json::Value, QueryError> {
    Ok(match value {
        Value::Null => serde_json::Value::Null,
        Value::Typed(value) => value.to_json(),
        Value::Bool(value) => serde_json::Value::Bool(*value),
        Value::Int64(value) => serde_json::Value::Number((*value).into()),
        Value::Float64(value) => serde_json::Number::from_f64(*value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| QueryError::General(NON_FINITE_WRITE_VALUE_ERROR.to_string()))?,
        Value::String(value) => serde_json::Value::String(value.clone()),
        Value::Array(value) => value.to_storage_json(),
        Value::Vector(value) => serde_json::Value::Array(
            value
                .values
                .iter()
                .map(|value| {
                    serde_json::Number::from_f64((*value).into())
                        .map(serde_json::Value::Number)
                        .ok_or_else(|| {
                            QueryError::General(NON_FINITE_WRITE_VALUE_ERROR.to_string())
                        })
                })
                .collect::<Result<_, _>>()?,
        ),
        Value::Json(value) => value.clone(),
    })
}

pub(crate) fn value_to_json_for_field(
    field: &str,
    value: &Value,
    data_type: &DataType,
    session: Option<&CassieSession>,
) -> Result<serde_json::Value, QueryError> {
    if let Value::Array(array) = value {
        if let Some(converted) = converted_elements(field, array, data_type, session)? {
            return value_to_json(&Value::Array(converted));
        }
    }

    let as_text = dml_text_assignment::as_text(value, data_type, session)?;
    let value = as_text.as_ref().unwrap_or(value);

    if let Value::String(text) = value {
        if let Some(stored) = assigned_text(text, data_type, session)? {
            return Ok(serde_json::Value::String(stored));
        }
    }

    if let (DataType::Json | DataType::Jsonb, Value::String(text)) = (data_type, value) {
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
        let parsed = cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
            text.as_bytes(),
            controls.as_ref(),
        )
        .map_err(|error| match error {
            cassie_runtime::accounted::json_arena::ValueParseError::Invalid => {
                cassie_runtime::CassieError::Parse(format!(
                    "field '{field}' expects JSON: {}",
                    cassie_runtime::accounted::json_arena::syntax_error(text.as_bytes())
                ))
            }
            cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => error,
        })?;
        if *data_type == DataType::Json {
            return Ok(serde_json::Value::String(text.clone()));
        }
        crate::types::jsonb::format(parsed.get())
            .map_err(cassie_runtime::CassieError::TypeInput)?;
        return Ok(parsed.get().clone());
    }

    if let (DataType::Vector(dimensions), Value::String(text)) = (data_type, value) {
        return vector_literal_to_json(field, text, *dimensions);
    }

    if (matches!(data_type, DataType::Composite(_))
        || crate::executor::scan::composite_array_descriptor(data_type).is_some()
        || crate::types::enum_type::is_enum_family(data_type))
        && !matches!(value, Value::Null)
    {
        let assigned = match (data_type, value) {
            (DataType::Composite(descriptor), _) => {
                let controls =
                    crate::midge::adapter::PublicationControlScope::current_query_controls();
                crate::executor::filter::assign_record(value, descriptor, controls.as_ref())?
            }
            // A value read back from a row (`EXCLUDED.col`, `SET a = b`) is the
            // stored array document; it is retyped, not parsed as array text.
            (DataType::Array(_), Value::Json(document))
                if crate::executor::scan::composite_array_descriptor(data_type).is_some() =>
            {
                crate::executor::scan::try_json_to_typed_value(document, data_type)?
            }
            _ => crate::executor::filter::cast_value(value, data_type)?,
        };
        return value_to_json(&assigned);
    }

    if let Some(assigned) = numeric_assignment(value, data_type)? {
        return value_to_json(&assigned);
    }

    if let Some(session) = session.and_then(CassieSession::binding_temporal_session) {
        if let Some(assigned) =
            crate::executor::filter::temporal::assign(value, data_type, &session)
        {
            return value_to_json(&assigned?);
        }
    }

    if let Some(fitted) = fit_character_length(value, data_type) {
        return value_to_json(&fitted);
    }

    dml_text_assignment::refuse_text(field, value, data_type)?;
    value_to_json(value)
}

/// The array that a column of `data_type` stores for `array` when each element is
/// converted as a single value of its type is: the text given to a `json[]` or
/// `jsonb[]` column is its document, a date or time is read or converted in the
/// time zone of the session, and a number is converted to the number type of
/// the column. `None` for another column, and where nothing is converted.
fn converted_elements(
    field: &str,
    array: &SqlArray,
    data_type: &DataType,
    session: Option<&CassieSession>,
) -> Result<Option<SqlArray>, QueryError> {
    let Some(element_type) = crate::executor::filter::temporal::arrays::element(data_type) else {
        return Ok(None);
    };
    let element_type = element_type.flattened();
    if array
        .elements()
        .iter()
        .any(|element| is_numeric_assignment(element, element_type))
    {
        return converted_numbers(array, element_type).map(Some);
    }
    let is_json = element_type.is_json();
    let is_temporal = crate::executor::filter::temporal::arrays::kind(element_type).is_some();
    let is_character = crate::sql::binder::assignment_casts::character_type(element_type);
    let is_number = matches!(
        element_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Extended(
                crate::types::extended::ExtendedType::Numeric(_)
                    | crate::types::extended::ExtendedType::Real
            )
    );
    if !(is_json || is_temporal || is_character || is_number) {
        return Ok(None);
    }
    let controls = session.and_then(CassieSession::statement_execution_controls);
    let elements = array
        .elements()
        .iter()
        .map(|element| {
            if matches!(element, Value::Null) {
                return Ok(Value::Null);
            }
            if is_json && matches!(element, Value::String(_)) {
                return value_to_json_for_field(field, element, element_type, session).and_then(
                    |stored| match stored {
                        serde_json::Value::String(raw) => serde_json::from_str(&raw)
                            .map(Value::Json)
                            .map_err(|error| {
                                QueryError::General(format!("invalid JSON array element: {error}"))
                            }),
                        document => Ok(Value::Json(document)),
                    },
                );
            }
            if is_temporal {
                return match element {
                    Value::String(_) | Value::Typed(_) => {
                        value_to_json_for_field(field, element, element_type, session).map(
                            |stored| stored_time(stored, element_type).unwrap_or(element.clone()),
                        )
                    }
                    _ => Ok(element.clone()),
                };
            }
            if is_character {
                let fitted =
                    fit_character_length(element, element_type).unwrap_or_else(|| element.clone());
                return crate::executor::filter::cast_value_in(&fitted, element_type, controls);
            }
            if is_number {
                return crate::executor::filter::cast_value_in(element, element_type, controls);
            }
            Ok(element.clone())
        })
        .collect::<Result<Vec<_>, _>>()?;
    SqlArray::new(array.dimensions().to_vec(), elements)
        .map(Some)
        .map_err(|message| cassie_runtime::CassieError::ArrayInput(message).into())
}

fn converted_numbers(array: &SqlArray, element_type: &DataType) -> Result<SqlArray, QueryError> {
    let elements = array
        .elements()
        .iter()
        .map(|element| {
            numeric_assignment(element, element_type)
                .map(|assigned| assigned.unwrap_or_else(|| element.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    SqlArray::new(array.dimensions().to_vec(), elements)
        .map_err(|message| cassie_runtime::CassieError::ArrayInput(message).into())
}

/// The array element that a row holds for a stored date or time, so that
/// `RETURNING` shows it as a later query does: with a time zone it is the
/// instant, otherwise its text. `None` for another document.
fn stored_time(stored: serde_json::Value, element_type: &DataType) -> Option<Value> {
    if let DataType::Extended(kind) = element_type {
        if let Ok(typed) = kind.from_json(&stored) {
            return Some(Value::Typed(typed));
        }
    }
    match stored {
        serde_json::Value::String(text) => Some(Value::String(text)),
        _ => None,
    }
}

/// The stored spelling of `text` assigned to a column of `data_type`, read
/// with the time zone, date order and clock of the statement's session.
fn assigned_text(
    text: &str,
    data_type: &DataType,
    session: Option<&CassieSession>,
) -> Result<Option<String>, QueryError> {
    use crate::types::stored_text::{follows_session, stored_text};
    let stored = stored_text(text, data_type);
    if stored.as_deref() == Some(text) || !follows_session(data_type) {
        return Ok(stored);
    }
    match session.and_then(CassieSession::binding_temporal_session) {
        Some(session) => crate::types::session_text::text_in_session(text, data_type, &session)
            .map_err(QueryError::from),
        None => Ok(stored),
    }
}

/// Assignment to a length-limited character column drops excess trailing
/// spaces, as the SQL standard requires. Any other excess keeps its length
/// and is rejected with `22001` by payload validation.
fn fit_character_length(value: &Value, data_type: &DataType) -> Option<Value> {
    let (limit, padded) = match data_type {
        DataType::Varchar {
            length: Some(length),
        } => (*length as usize, false),
        DataType::Char { length } => (length.unwrap_or(1) as usize, true),
        _ => return None,
    };
    let Value::String(text) = value else {
        return None;
    };
    let count = text.chars().count();
    if count <= limit {
        if !padded || count == limit {
            return Some(Value::String(text.clone()));
        }
        let mut text = text.clone();
        text.extend(std::iter::repeat_n(' ', limit - count));
        return Some(Value::String(text));
    }
    let (kept, _) = text.char_indices().nth(limit)?;
    text[kept..].chars().all(|excess| excess == ' ').then(|| {
        let mut kept = text[..kept].to_string();
        if padded && kept.chars().count() < limit {
            kept.extend(std::iter::repeat_n(' ', limit - kept.chars().count()));
        }
        Value::String(kept)
    })
}

/// The type an untyped string literal is converted to when it is assigned to
/// a column of `data_type`. Other column types accept their text form as is.
fn unknown_literal_target(data_type: &DataType) -> Option<&DataType> {
    match data_type {
        DataType::Domain(descriptor) => unknown_literal_target(&descriptor.base),
        DataType::SmallInt
        | DataType::Int
        | DataType::BigInt
        | DataType::Float
        | DataType::Boolean
        | DataType::Bytea
        | DataType::Array(_) => Some(data_type),
        _ => None,
    }
}

/// An untyped string literal takes the type of the column it is assigned to,
/// as `INSERT INTO t (int_column) VALUES ('7')` does in PostgreSQL.
pub(super) fn unknown_literal_value(
    value: Value,
    data_type: &DataType,
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    match unknown_literal_target(data_type) {
        Some(target) if matches!(value, Value::String(_)) => {
            crate::executor::filter::cast_value_in(
                &value,
                target,
                session.and_then(CassieSession::statement_execution_controls),
            )
        }
        _ => Ok(value),
    }
}

/// The assignment cast of a native `numeric` or `real` value into a
/// `double precision` or integer column.
fn numeric_assignment(value: &Value, data_type: &DataType) -> Result<Option<Value>, QueryError> {
    if !is_numeric_assignment(value, data_type) {
        return Ok(None);
    }
    crate::executor::filter::cast_value(value, data_type).map(Some)
}

fn is_numeric_assignment(value: &Value, data_type: &DataType) -> bool {
    use crate::types::extended::ExtendedType;
    use crate::types::typed::TypedValue;
    matches!(
        value,
        Value::Typed(TypedValue::Numeric(_) | TypedValue::Real(_)) | Value::Float64(_)
    ) && matches!(
        data_type,
        DataType::Float
            | DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
    )
}

/// Coerces a pgvector-style text literal such as `'[1,2,3]'` into a JSON array.
///
/// A literal that is not a vector of the declared width stays a string so schema
/// validation reports the mismatch; a component outside the f32 range is a range error.
pub(super) fn vector_literal_to_json(
    field: &str,
    text: &str,
    expected_dimensions: Option<usize>,
) -> Result<serde_json::Value, QueryError> {
    use crate::vector::text::{visit_components_with_dimension, TextVectorError};

    let range_error = || {
        QueryError::General(format!(
            "field '{field}' vector element is outside f32 range"
        ))
    };
    let dimensions = match visit_components_with_dimension(text, expected_dimensions, |_| {}) {
        Ok(dimensions) => dimensions,
        Err(TextVectorError::Shape) => return Ok(serde_json::Value::String(text.to_string())),
        Err(TextVectorError::Range) => return Err(range_error()),
    };
    // Validation has completed before allocating the exact known-width output.
    // Each callback receives a finite f32; its f64 promotion is a JSON number.
    let mut components = Vec::with_capacity(dimensions);
    visit_components_with_dimension(text, Some(dimensions), |component| {
        components.push(serde_json::Value::from(f64::from(component)));
    })
    .map_err(|_| range_error())?;
    Ok(serde_json::Value::Array(components))
}

fn update_assignment_to_json(
    field: &str,
    value: &Value,
    schema: &CollectionSchema,
    session: Option<&CassieSession>,
) -> Result<serde_json::Value, QueryError> {
    if let Some(field_meta) = schema
        .fields
        .iter()
        .find(|candidate| candidate.name == field)
    {
        if matches!(
            field_meta.data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ) {
            if let Value::Float64(number) = value {
                if let Some(integer) = integral_json_number(*number) {
                    return Ok(serde_json::Value::Number(integer));
                }
            }
        }
    }

    if let Some(field_meta) = schema
        .fields
        .iter()
        .find(|candidate| candidate.name == field)
    {
        return value_to_json_for_field(field, value, &field_meta.data_type, session);
    }

    value_to_json(value)
}

fn apply_update_value(
    payload: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    value: &Value,
    schema: &CollectionSchema,
    session: Option<&CassieSession>,
) -> Result<(), QueryError> {
    if matches!(value, Value::Null)
        && schema
            .fields
            .iter()
            .any(|column| column.name == field && column.data_type.is_json())
    {
        payload.remove(field);
    } else {
        payload.insert(
            field.to_string(),
            update_assignment_to_json(field, value, schema, session)?,
        );
    }
    Ok(())
}

fn inserted_row_to_batch_row(
    row_id: &str,
    schema: &CollectionSchema,
    payload: &serde_json::Value,
) -> BatchRow {
    let mut row = Vec::with_capacity(schema.fields.len() + 1);
    row.push((
        ROW_IDENTITY_COLUMN.into(),
        Value::String(row_id.to_string()),
    ));

    for field in &schema.fields {
        let value = payload.get(&field.name).map_or(Value::Null, |value| {
            stored_field_value(value, &field.data_type)
        });
        row.push((field.name.as_str().into(), value));
    }

    BatchRow::new(row)
}

/// The SQL value of a column of `data_type` that a row holds as `value`.
fn stored_field_value(value: &serde_json::Value, data_type: &DataType) -> Value {
    if data_type.is_json() {
        return crate::executor::scan::json_to_typed_value(value, data_type);
    }
    if matches!(
        data_type,
        DataType::Array(_) | DataType::Composite(_) | DataType::Enum(_)
    ) {
        return crate::executor::scan::json_to_typed_value(value, data_type);
    }
    if let DataType::Extended(kind) = data_type {
        return kind
            .from_json(value)
            .map_or_else(|_| json_to_value(value), Value::Typed);
    }
    crate::types::extended::temporal_column_value(value, data_type)
        .map_or_else(|| json_to_value(value), Value::Typed)
}

#[cfg(test)]
mod json_carrier_tests {
    use super::stored_field_value;
    use crate::types::{DataType, Value};

    #[test]
    fn should_distinguish_raw_json_text_from_a_jsonb_document_string() {
        // Arrange
        let stored_string = serde_json::Value::String("\"value\"".into());

        // Act
        let json = stored_field_value(&stored_string, &DataType::Json);
        let jsonb = stored_field_value(&stored_string, &DataType::Jsonb);

        // Assert
        assert_eq!(json, Value::String("\"value\"".into()));
        assert_eq!(jsonb, Value::Json(stored_string));
    }
}

fn dml_returning_columns(
    returning: &[SelectItem],
    schema: Option<&CollectionSchema>,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Vec<ColumnMeta> {
    let mut columns = aggregate::columns_from_projection(returning, schema, user_functions);
    aggregate::normalize_dml_returning_identity_columns(
        &mut columns,
        returning,
        schema.is_some_and(CollectionSchema::declares_id),
    );
    columns
}

fn json_to_value(value: &serde_json::Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    if let Some(value) = value.as_str() {
        return Value::String(value.to_string());
    }
    if let Some(value) = value.as_bool() {
        return Value::Bool(value);
    }
    if let Some(value) = value.as_i64() {
        return Value::Int64(value);
    }
    if let Some(value) = value.as_u64().and_then(|value| i64::try_from(value).ok()) {
        return Value::Int64(value);
    }
    if let Some(value) = value.as_f64() {
        return Value::Float64(value);
    }
    Value::Json(value.clone())
}

fn integral_json_number(value: f64) -> Option<serde_json::Number> {
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    format!("{value:.0}").parse::<i64>().ok().map(Into::into)
}

#[derive(Clone, Copy)]
struct DmlResultContext<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    table: &'a str,
    returning: &'a [SelectItem],
    params: &'a [Value],
    user_functions: &'a HashMap<String, FunctionMeta>,
    command_prefix: &'a str,
    controls: &'a QueryExecutionControls,
    statement_read_controls: &'a QueryExecutionControls,
    /// The row shape a joined mutation's `RETURNING` resolves against.
    returning_schema: Option<&'a CollectionSchema>,
}

fn row_id_from_batch_row(row: &BatchRow) -> Result<String, QueryError> {
    row_id_ref_from_batch_row(row).map(str::to_owned)
}

fn row_id_ref_from_batch_row(row: &BatchRow) -> Result<&str, QueryError> {
    match row.get(ROW_IDENTITY_COLUMN) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value),
        _ => Err(QueryError::General(
            "scanned row is missing internal row id".to_string(),
        )),
    }
}
