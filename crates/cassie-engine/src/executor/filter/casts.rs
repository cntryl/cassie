//! Source-aware scalar casts, shared by runtime and semantic constants.
use super::{cast_scalar, DataType, QueryError, ScalarValue};
use crate::sql::binder::assignment_casts;
use crate::types::{
    extended::{numeric::Numeric, ExtendedType},
    Value,
};

pub(super) fn scalar(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    if *target == DataType::Name {
        return name(value, source, controls);
    }
    if let Some(value) = json_scalar_cast(value, target, source, controls)? {
        return Ok(value);
    }
    if let Some(value) = super::temporal::arrays::cast(value, target, source, controls) {
        return value;
    }
    if let Some(value) = super::character_arrays::cast(value, target, source, controls, None, true)
    {
        return value;
    }
    if let Some(value) = text_cast(value, target, source, controls)? {
        return Ok(value);
    }
    if matches!(target, DataType::Array(_)) && source == Some(target) {
        return Ok(value.clone());
    }
    if let (DataType::Array(element), ScalarValue::Array(_)) = (target, value) {
        if source.is_some_and(|source| source != target && matches!(source, DataType::Array(_))) {
            return super::text_arrays::cast(value, element, controls);
        }
    }
    if let Some(value) = timestamp_array_cast(value, target, source, controls)? {
        return Ok(value);
    }
    if let Some(value) = bytea_integer_cast(value, target, source)? {
        return Ok(value);
    }
    if let Some(value) = integer_text_cast(value, target, controls) {
        return value;
    }
    if let Some(value) = special_scalar_cast(value, target, source, controls)? {
        return Ok(value);
    }
    if let Some(value) = formatted_text_cast(value, target, source, controls)? {
        return Ok(value);
    }
    cast_scalar(value, target, controls)
}

fn json_scalar_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Option<ScalarValue>, QueryError> {
    if !source.is_some_and(DataType::is_json) {
        return Ok(None);
    }
    if matches!(
        target,
        DataType::Text | DataType::Varchar { .. } | DataType::Json | DataType::Jsonb
    ) {
        return Ok(None);
    }
    let input = match value {
        ScalarValue::Json(input) | ScalarValue::Str(input) => input,
        ScalarValue::Null => return Ok(Some(ScalarValue::Null)),
        _ => return Ok(None),
    };
    let document: serde_json::Value = serde_json::from_str(input)
        .map_err(|error| QueryError::General(format!("cannot cast JSON value: {error}")))?;
    if document.is_null() {
        return Ok(Some(ScalarValue::Null));
    }
    if let serde_json::Value::Number(number) = &document {
        if matches!(
            target,
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Extended(
                    crate::types::extended::ExtendedType::Numeric(_)
                        | crate::types::extended::ExtendedType::Real
                )
        ) {
            let parsed = crate::types::extended::numeric::parse_text(&number.to_string()).map_err(
                |error| QueryError::Cassie(cassie_runtime::CassieError::TypeInput(error)),
            )?;
            return super::cast_scalar(
                &ScalarValue::Typed(crate::types::typed::TypedValue::Numeric(parsed)),
                target,
                controls,
            )
            .map(Some);
        }
    }
    if let serde_json::Value::Bool(value) = document {
        if *target == DataType::Boolean {
            return Ok(Some(ScalarValue::Bool(value)));
        }
    }
    Ok(None)
}

/// The text of the value, cut to the length of a name. A boolean has a cast of
/// its own to `TEXT` but not to a name, which gets its output form.
fn name(
    value: &ScalarValue,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let text = match value {
        ScalarValue::Bool(value) => ScalarValue::Str(if *value { "t" } else { "f" }.to_owned()),
        value => scalar(value, &DataType::Text, source, controls)?,
    };
    cast_scalar(&text, &DataType::Name, controls)
}

fn text_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Option<ScalarValue>, QueryError> {
    if source == Some(&DataType::Jsonb)
        && matches!(target, DataType::Text | DataType::Varchar { .. })
    {
        return jsonb_text(value, controls).map(Some);
    }
    if matches!(target, DataType::Text | DataType::Varchar { .. }) {
        if let Some(formatted) = format_array_text(value, source, controls) {
            return Ok(Some(formatted));
        }
        if matches!(value, ScalarValue::Json(_)) || source == Some(&DataType::Json) {
            let validate =
                source != Some(&DataType::Json) || !matches!(value, ScalarValue::Json(_));
            return json_text(value, controls, validate).map(Some);
        }
    }
    Ok(None)
}

/// The elements of a timestamp array are the text a column stores, which names
/// UTC. An array of another type converts them as timestamps.
fn timestamp_array_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Option<ScalarValue>, QueryError> {
    let (DataType::Array(element), ScalarValue::Array(array)) = (target, value) else {
        return Ok(None);
    };
    if !source.is_some_and(assignment_casts::timestamp_array) {
        return Ok(None);
    }
    let timestamp = ExtendedType::Timestamp { precision: None };
    let elements = array
        .elements()
        .iter()
        .map(|value| {
            let value = match value {
                Value::String(text) => Value::Typed(
                    timestamp
                        .parse_text(text)
                        .map_err(super::temporal::type_error)?,
                ),
                other => other.clone(),
            };
            super::cast_value_in(&value, element, controls)
        })
        .collect::<Result<Vec<_>, _>>()?;
    crate::types::SqlArray::new(array.dimensions().to_vec(), elements)
        .map(|array| Some(ScalarValue::Array(array)))
        .map_err(|message| cassie_runtime::CassieError::ArrayInput(message).into())
}

fn bytea_integer_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
) -> Result<Option<ScalarValue>, QueryError> {
    if *target == DataType::Bytea {
        if let Some(width) = source.and_then(crate::types::IntegerWidth::from_data_type) {
            return super::bytea_casts::encode(value, width).map(Some);
        }
    }
    if source == Some(&DataType::Bytea) {
        if let Some(width) = crate::types::IntegerWidth::from_data_type(target) {
            return super::bytea_casts::decode(value, width).map(Some);
        }
    }
    Ok(None)
}

fn integer_text_cast(
    value: &ScalarValue,
    target: &DataType,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Option<Result<ScalarValue, QueryError>> {
    if let (ScalarValue::Str(input), Some(width)) =
        (value, crate::types::IntegerWidth::from_data_type(target))
    {
        Some(super::integers::controlled_input(input, width, controls))
    } else {
        None
    }
}

fn special_scalar_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Option<ScalarValue>, QueryError> {
    // Explicit typmod casts truncate; assignment and function coercion still
    // use cast_scalar's bounded validation. Format the source before applying
    // the width so CHAR blanks and temporal spellings keep their SQL identity.
    if let DataType::Char { length } = target {
        if length.is_none() && matches!(source, Some(DataType::Char { .. })) {
            // Stored CHAR values omit blanks. Restore the source width before
            // an unbounded bpchar result loses its typmod.
            return character(value, character_width(target, source), controls).map(Some);
        }
        let text = scalar(value, &DataType::Text, source, controls)?;
        return character(&text, *length, controls).map(Some);
    }
    if let DataType::Varchar {
        length: Some(width),
    } = target
    {
        return varchar(value, *width, source, controls).map(Some);
    }
    if *target == DataType::Date && source == Some(&DataType::Timestamp) {
        if let ScalarValue::Str(text) = value {
            return crate::types::temporal::parse_timestamp(text)
                .map(|timestamp| {
                    ScalarValue::Str(crate::types::temporal::format_date(timestamp.date()))
                })
                .map_err(QueryError::General)
                .map(Some);
        }
    }
    if matches!(target, DataType::Text | DataType::Varchar { .. })
        && matches!(source, Some(DataType::Char { .. }))
    {
        if let ScalarValue::Str(text) = value {
            return cast_scalar(
                &ScalarValue::Str(crate::types::char_text::canonical_char_text(text).to_owned()),
                target,
                controls,
            )
            .map(Some);
        }
    }
    if *target == DataType::Boolean {
        if let ScalarValue::Str(input) = value {
            return crate::types::boolean::parse_text(input)
                .map(ScalarValue::Bool)
                .ok_or_else(|| {
                    QueryError::Cassie(cassie_runtime::CassieError::from(
                        crate::types::BooleanInputError,
                    ))
                })
                .map(Some);
        }
    }
    if *target == DataType::Float {
        if let Some(value) = float_input(value) {
            return value.map(Some);
        }
    }
    Ok(None)
}

fn formatted_text_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<Option<ScalarValue>, QueryError> {
    if matches!(target, DataType::Text | DataType::Varchar { .. }) {
        if source == Some(&DataType::Float) {
            if let ScalarValue::Float(value) = value {
                return cast_scalar(
                    &ScalarValue::Str(crate::types::float_text::format(*value)),
                    target,
                    controls,
                )
                .map(Some);
            }
        }
        if let ScalarValue::Str(text) = value {
            if let Some(formatted) = temporal_text(text, source) {
                return cast_scalar(&ScalarValue::Str(formatted?), target, controls).map(Some);
            }
        }
    }
    Ok(None)
}

/// The text of a timestamp or a time that is held as text itself.
/// The elements of an array are held that way, also when it declares a precision.
fn temporal_text(text: &str, source: Option<&DataType>) -> Option<Result<String, QueryError>> {
    let (formatted, kind) = match source? {
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => (
            crate::types::temporal::timestamp_text(text),
            ExtendedType::Timestamp { precision: None },
        ),
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => (
            crate::types::temporal::time_text(text),
            ExtendedType::Time { precision: None },
        ),
        _ => return None,
    };
    // `infinity`, a year outside 0001 to 9999 and `24:00:00` have no plain
    // calendar value, only a typed one.
    Some(formatted.or_else(|error| {
        kind.parse_text(text)
            .map(|value| value.text())
            .map_err(|_| QueryError::General(error))
    }))
}

fn float_input(value: &ScalarValue) -> Option<Result<ScalarValue, QueryError>> {
    match value {
        ScalarValue::Float(value) => Some(Ok(ScalarValue::Float(*value))),
        // A finite number that is too large for a double is refused.
        ScalarValue::Typed(crate::types::typed::TypedValue::Numeric(
            special @ (Numeric::NaN | Numeric::Infinity | Numeric::NegInfinity),
        )) => Some(Ok(ScalarValue::Float(special.to_f64()))),
        ScalarValue::Str(text) => Some(
            crate::types::float_input::parse(text)
                .map(ScalarValue::Float)
                .map_err(|error| {
                    QueryError::Cassie(cassie_runtime::CassieError::FloatInput(error))
                }),
        ),
        _ => None,
    }
}

fn jsonb_text(
    value: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let document = match value {
        // A function or a subquery hands a document on as its text.
        ScalarValue::Str(text) => ScalarValue::Json(text.clone()),
        value => super::json_concat::as_json_document(value)?,
    };
    let ScalarValue::Json(text) = document else {
        return Ok(ScalarValue::Null);
    };
    crate::types::jsonb::canonical_with_controls(&text, controls)
        .map(ScalarValue::Str)
        .map_err(Into::into)
}

fn json_text(
    value: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
    validate: bool,
) -> Result<ScalarValue, QueryError> {
    let text = match value {
        ScalarValue::Json(text) | ScalarValue::Str(text) => text,
        ScalarValue::Null => return Ok(ScalarValue::Null),
        _ => return Err(QueryError::General("cannot cast value to JSON text".into())),
    };
    if validate {
        cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
            text.as_bytes(),
            controls,
        )
        .map_err(|error| match error {
            cassie_runtime::accounted::json_arena::ValueParseError::Invalid => QueryError::General(
                cassie_runtime::accounted::json_arena::syntax_error(text.as_bytes()),
            ),
            cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => {
                error.into()
            }
        })?;
    }
    Ok(ScalarValue::Str(text.clone()))
}

fn format_array_text(
    value: &ScalarValue,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Option<ScalarValue> {
    let Some(DataType::Array(element_type)) = source else {
        return None;
    };
    match value {
        ScalarValue::Json(input) => {
            let array = crate::types::array::parse_json_document(input).ok()?;
            crate::types::array::format_text_array(&array, element_type).map(ScalarValue::Str)
        }
        ScalarValue::Array(array) => crate::types::array_value::format_text_in(
            array,
            element_type,
            &super::temporal::session_of(controls),
        )
        .map(ScalarValue::Str),
        _ => None,
    }
}

fn varchar(
    value: &ScalarValue,
    width: u32,
    source: Option<&DataType>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let value = scalar(value, &DataType::Text, source, controls)?;
    Ok(match value {
        ScalarValue::Str(mut text) => {
            let width = usize::try_from(width).unwrap_or(usize::MAX);
            if let Some((boundary, _)) = text.char_indices().nth(width) {
                text.truncate(boundary);
            }
            ScalarValue::Str(text)
        }
        value => value,
    })
}

/// Conversions from exact NUMERIC tokens stay in the folding/runtime phase.
/// They must never acquire unknown-string input semantics: an integer type
/// rounds a fraction and refuses a value out of its range, as `numeric` does.
pub(super) fn numeric_literal(
    input: &str,
    target: &DataType,
    identity: crate::sql::ast::CastIdentity,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    if identity != crate::sql::ast::CastIdentity::Scalar
        || matches!(
            target,
            DataType::Extended(crate::types::extended::ExtendedType::Numeric(_))
        )
    {
        let value = crate::types::extended::numeric::parse_text(input)
            .map_err(|error| QueryError::Cassie(cassie_runtime::CassieError::TypeInput(error)))?;
        return super::cast_scalar(
            &ScalarValue::Typed(crate::types::typed::TypedValue::Numeric(value)),
            target,
            controls,
        );
    }
    if let Some(width) = crate::types::IntegerWidth::from_data_type(target) {
        if !input.contains(['.', 'e', 'E']) {
            return super::integers::controlled_input(input, width, controls);
        }
        let value = crate::types::extended::numeric::parse_text(input)
            .map_err(|error| QueryError::Cassie(cassie_runtime::CassieError::TypeInput(error)))?;
        return super::cast_scalar(
            &ScalarValue::Typed(crate::types::typed::TypedValue::Numeric(value)),
            target,
            controls,
        );
    }
    if *target == DataType::Float {
        return crate::types::float_input::parse(input)
            .map(ScalarValue::Float)
            .map_err(|error| QueryError::Cassie(cassie_runtime::CassieError::FloatInput(error)));
    }
    match target {
        DataType::Text | DataType::Varchar { length: None } => {
            return Ok(ScalarValue::Str(input.into()))
        }
        DataType::Varchar {
            length: Some(length),
        } => {
            return Ok(ScalarValue::Str(
                input
                    .chars()
                    .take(usize::try_from(*length).unwrap_or(usize::MAX))
                    .collect(),
            ))
        }
        _ => {}
    }
    let value = crate::types::extended::numeric::parse_text(input)
        .map_err(|error| QueryError::Cassie(cassie_runtime::CassieError::TypeInput(error)))?;
    super::cast_scalar(
        &ScalarValue::Typed(crate::types::typed::TypedValue::Numeric(value)),
        target,
        controls,
    )
}

pub(super) const fn character_width(target: &DataType, source: Option<&DataType>) -> Option<u32> {
    match (target, source) {
        (
            DataType::Char { length: None },
            Some(DataType::Char {
                length: Some(width),
            }),
        )
        | (
            DataType::Char {
                length: Some(width),
            },
            _,
        ) => Some(*width),
        _ => None,
    }
}

/// SQL explicit character casts apply a character-counted typmod. An absent
/// typmod is the unbounded bpchar input/result identity, not SQL CHAR's default 1.
pub(super) fn character(
    value: &ScalarValue,
    width: Option<u32>,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let Some(text) = super::cast_to_text(value) else {
        return Ok(ScalarValue::Null);
    };
    if width.is_none() {
        return Ok(ScalarValue::Str(text));
    }
    let plan = crate::types::char_text::conversion_plan(&text, width, true, true)
        .map_err(cassie_runtime::CassieError::TypeInput)?;
    let mut result = String::new();
    result
        .try_reserve_exact(plan.output_bytes)
        .map_err(|error| {
            cassie_runtime::CassieError::ResourceLimit(format!(
                "unable to allocate character output: {error}"
            ))
        })?;
    if result.capacity() > plan.output_bytes {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "allocator exceeded admitted character output capacity".into(),
        )
        .into());
    }
    result.push_str(&text[..plan.prefix_bytes]);
    let mut remaining = plan.padding;
    while remaining > 0 {
        if let Some(controls) = controls {
            controls.check_interruption()?;
        }
        let count = remaining.min(4096);
        result.extend(std::iter::repeat_n(' ', count));
        remaining -= count;
    }
    Ok(ScalarValue::Str(result))
}

/// Assignment/input VARCHAR keeps its bounded validation rather than explicit truncation.
pub(super) fn bounded_varchar(
    value: &ScalarValue,
    max_length: Option<u32>,
) -> Result<ScalarValue, QueryError> {
    let value = super::cast_to_text(value)
        .filter(|value| {
            max_length.is_none_or(|max_length| {
                usize::try_from(max_length)
                    .is_ok_and(|max_length| value.chars().count() <= max_length)
            })
        })
        .ok_or_else(|| QueryError::General("cannot cast value to VARCHAR".to_string()))?;
    Ok(ScalarValue::Str(value))
}

/// Upper bound for simultaneously retained expanding cast intermediates.
pub(crate) fn cast_scratch_bytes(expr: &crate::sql::ast::Expr) -> Result<usize, QueryError> {
    use cassie_runtime::memory::retained::{add, mul};
    let mut bytes = match expr {
        crate::sql::ast::Expr::Cast {
            data_type: DataType::Char {
                length: Some(width),
            },
            ..
        } => mul(
            usize::try_from(*width)
                .map_err(|_| QueryError::General("CHAR width overflow".into()))?,
            8,
        )?,
        crate::sql::ast::Expr::Cast {
            data_type: DataType::Bytea,
            source_type: Some(source),
            ..
        } => super::bytea_casts::scratch_bytes(source),
        _ => 0,
    };
    expr.try_visit_children(|child| {
        bytes = add(bytes, cast_scratch_bytes(child)?)?;
        Ok::<_, QueryError>(())
    })?;
    Ok(bytes)
}

/// Text input can expand twofold into the canonical hex carrier. Reserve
/// both evaluator/result copies before conversion; bound parameters already
/// reserve their reached copies through the lazy constant resolver.
pub(super) fn bytea_literal_scratch(expr: &crate::sql::ast::Expr) -> Result<usize, QueryError> {
    use cassie_runtime::memory::retained::{add, mul};
    let crate::sql::ast::Expr::Cast {
        expr,
        data_type: DataType::Bytea,
        ..
    } = expr
    else {
        return Ok(0);
    };
    let mut input = expr.as_ref();
    while let crate::sql::ast::Expr::Cast { expr, .. } = input {
        input = expr;
    }
    if let crate::sql::ast::Expr::StringLiteral(text) = input {
        Ok(mul(add(2, mul(text.len(), 2)?)?, 2)?)
    } else {
        Ok(0)
    }
}

#[cfg(test)]
#[path = "casts_character_tests.rs"]
mod character_tests;
