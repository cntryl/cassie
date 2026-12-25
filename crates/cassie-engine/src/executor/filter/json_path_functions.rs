//! Finite variadic TEXT paths over native JSON document identities.
use super::super::{QueryError, ScalarValue, Value};
use crate::sql::functions::{self, json::JsonFunction, FunctionId};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, decoded_document_bytes, mul, serialized_json_bytes};
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "json_path_raw_function_tests.rs"]
mod raw_function_tests;

#[cfg(test)]
#[path = "json_path_result_owner_tests.rs"]
mod owner_tests;

#[cfg(test)]
#[path = "json_path_tree_owner_tests.rs"]
mod tree_owner_tests;

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Option<Result<Value, QueryError>> {
    match functions::function(name)?.id {
        FunctionId::Json(JsonFunction::ExtractPath { binary, as_text }) => {
            Some(extract(args, binary, as_text, controls, owner))
        }
        FunctionId::Json(JsonFunction::PathMatch) => Some(path_match(args, controls)),
        FunctionId::Json(
            kind @ (JsonFunction::PathExists
            | JsonFunction::PathQueryArray
            | JsonFunction::PathQueryFirst
            | JsonFunction::PathMatchTz
            | JsonFunction::PathExistsTz
            | JsonFunction::PathQueryArrayTz
            | JsonFunction::PathQueryFirstTz),
        ) => Some(path_function(kind, args, controls, owner)),
        FunctionId::Json(JsonFunction::SqlExists) => Some(sql_json_exists(args, controls)),
        _ => None,
    }
}

fn path_function(
    kind: JsonFunction,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Result<Value, QueryError> {
    path_function_classified(kind, args, controls, owner)
        .map_err(PathFunctionError::into_query_error)
}

fn path_function_classified(
    kind: JsonFunction,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Result<Value, PathFunctionError> {
    if !(2..=4).contains(&args.len()) {
        return Err(QueryError::General("invalid JSONPATH function arity".into()).into());
    }
    if args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let silent = match args.get(3) {
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(CassieError::InvalidParameterValue(
                "JSONPATH silent argument must be boolean".into(),
            )
            .into())
        }
        None => false,
    };
    path_function_borrowed(
        kind,
        &PathFunctionInputs {
            document: &args[0],
            path: &args[1],
            variables: args.get(2),
            silent: args.get(3),
        },
        silent,
        controls,
        owner,
    )
}

/// The SQL argument values supplied to one JSONPATH function call.
struct PathFunctionInputs<'a> {
    document: &'a Value,
    path: &'a Value,
    variables: Option<&'a Value>,
    silent: Option<&'a Value>,
}

fn path_function_borrowed(
    kind: JsonFunction,
    inputs: &PathFunctionInputs<'_>,
    silent: bool,
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Result<Value, PathFunctionError> {
    let &PathFunctionInputs {
        document: document_value,
        path: path_value,
        variables: variables_value,
        silent: silent_value,
    } = inputs;
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    let inputs = [
        Some(document_value),
        Some(path_value),
        variables_value,
        silent_value,
    ];
    let mut input_bytes = 0;
    let mut decoded_bytes = 0;
    for value in inputs.into_iter().flatten() {
        input_bytes = add(input_bytes, document_text_bytes(value, 16)?)?;
        decoded_bytes = add(
            decoded_bytes,
            // A path is parsed into its own steps, which are not JSON values.
            if std::ptr::eq(value, path_value) {
                cassie_runtime::accounted::json::serialized_decode_bytes(document_text_bytes(
                    value, 16,
                )?)?
            } else {
                decoded_document_bytes(value)?
            },
        )?;
    }
    let estimated_bytes = add(mul(decoded_bytes, 2)?, mul(input_bytes.max(8), 8)?)?;
    let mut reservation = controls
        .map(|controls| controls.reserve_query_memory(estimated_bytes))
        .transpose()?;
    let (document, document_parse_memory) = document_arg(document_value, controls)?;
    let original_path = string_arg(path_value, "JSONPATH")?;
    let (variables, variables_parse_memory) = match variables_value {
        Some(value) => document_arg(value, controls)?,
        None => (serde_json::Value::Object(serde_json::Map::new()), None),
    };
    if !variables.is_object() {
        return Err(CassieError::InvalidParameterValue(
            "JSONPATH vars argument must be a JSON object".into(),
        )
        .into());
    }
    let path_text = substitute_variables(original_path, &variables)?;
    let path = sql_json_path::JsonPath::new(&path_text)
        .map_err(|error| CassieError::Parse(error.to_string()))?;
    let timezone = timezone_offset(controls)?;
    let evaluated = evaluate_jsonpath_function(kind, &path, &document, &variables, timezone);
    let result = match evaluated {
        Ok(value) => value,
        Err(error) if silent && error.can_silent() => silent_result(kind),
        Err(error) => return Err(PathFunctionError::Evaluation(error)),
    };
    let output_bytes = match &result {
        PathResult::Exists(_) | PathResult::Match(_) => 1,
        PathResult::Array(values) => values
            .iter()
            .try_fold(0, |total, value| add(total, serialized_json_bytes(value)?))?,
        PathResult::First(Some(value)) => serialized_json_bytes(value)?,
        PathResult::First(None) => 0,
    };
    if let Some(reservation) = &mut reservation {
        reservation.try_grow(output_bytes.saturating_sub(estimated_bytes))?;
    }
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    drop(path);
    drop(path_text);
    drop(variables_parse_memory);
    drop(document_parse_memory);
    drop(variables);
    drop(document);
    let value = match result {
        PathResult::Exists(value) => Value::Bool(value),
        PathResult::Array(values) => Value::Json(serde_json::Value::Array(values)),
        PathResult::First(value) => value.map_or(Value::Null, Value::Json),
        PathResult::Match(value) => value.map_or(Value::Null, Value::Bool),
    };
    super::json_result_owner::retain_json_tree(value, reservation, owner, controls)
        .map_err(PathFunctionError::from)
}

fn sql_json_exists(
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    let [document, path, policy] = args else {
        return Err(QueryError::General("invalid JSON_EXISTS arity".into()));
    };
    if args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let policy = super::text_arg("JSON_EXISTS ON ERROR", policy)?
        .ok_or_else(|| CassieError::InvalidParameterValue("missing ON ERROR policy".into()))?;
    match path_function_borrowed(
        JsonFunction::PathExists,
        &PathFunctionInputs {
            document,
            path,
            variables: None,
            silent: None,
        },
        false,
        controls,
        None,
    ) {
        Ok(value) => Ok(value),
        Err(PathFunctionError::Query(error)) => Err(error),
        Err(PathFunctionError::Evaluation(error)) => {
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            match policy.to_ascii_lowercase().as_str() {
                "false" => Ok(Value::Bool(false)),
                "true" => Ok(Value::Bool(true)),
                "unknown" => Ok(Value::Null),
                "error" => Err(path_error(&error)),
                _ => Err(CassieError::InvalidParameterValue(
                    "JSON_EXISTS ON ERROR policy must be TRUE, FALSE, UNKNOWN, or ERROR".into(),
                )
                .into()),
            }
        }
    }
}

enum PathFunctionError {
    Evaluation(sql_json_path::EvalError),
    Query(QueryError),
}

impl PathFunctionError {
    fn into_query_error(self) -> QueryError {
        match self {
            Self::Evaluation(error) => path_error(&error),
            Self::Query(error) => error,
        }
    }
}

impl From<QueryError> for PathFunctionError {
    fn from(error: QueryError) -> Self {
        Self::Query(error)
    }
}

impl From<CassieError> for PathFunctionError {
    fn from(error: CassieError) -> Self {
        Self::Query(error.into())
    }
}

fn evaluate_jsonpath_function(
    kind: JsonFunction,
    path: &sql_json_path::JsonPath,
    document: &serde_json::Value,
    variables: &serde_json::Value,
    timezone: chrono::FixedOffset,
) -> Result<PathResult, sql_json_path::EvalError> {
    match kind {
        JsonFunction::PathExists => path
            .exists_with_vars(document, variables)
            .map(PathResult::Exists),
        JsonFunction::PathExistsTz => path
            .query_with_vars_tz(document, variables, timezone)
            .map(|items| PathResult::Exists(!items.is_empty())),
        JsonFunction::PathQueryArray => path
            .query_with_vars(document, variables)
            .map(|items| PathResult::Array(items.into_iter().map(json_item).collect())),
        JsonFunction::PathQueryArrayTz => path
            .query_with_vars_tz(document, variables, timezone)
            .map(|items| PathResult::Array(items.into_iter().map(json_item).collect())),
        JsonFunction::PathQueryFirst => path
            .query_first_with_vars(document, variables)
            .map(|item| PathResult::First(item.map(json_item))),
        JsonFunction::PathQueryFirstTz => path
            .query_with_vars_tz(document, variables, timezone)
            .map(|items| PathResult::First(items.into_iter().next().map(json_item))),
        JsonFunction::PathMatchTz => path
            .query_with_vars_tz(document, variables, timezone)
            .map(|items| {
                let [value] = items.as_slice() else {
                    return Err(sql_json_path::EvalError::ExpectSingleBoolean);
                };
                let value = value.as_ref();
                if value.is_null() {
                    return Ok(PathResult::Match(None));
                }
                value
                    .as_bool()
                    .map(|value| PathResult::Match(Some(value)))
                    .ok_or(sql_json_path::EvalError::ExpectSingleBoolean)
            })
            .and_then(|result| result),
        _ => unreachable!("path function dispatch selects a path function"),
    }
}

fn silent_result(kind: JsonFunction) -> PathResult {
    match kind {
        JsonFunction::PathExists | JsonFunction::PathExistsTz => PathResult::Exists(false),
        JsonFunction::PathQueryArray | JsonFunction::PathQueryArrayTz => {
            PathResult::Array(Vec::new())
        }
        JsonFunction::PathQueryFirst | JsonFunction::PathQueryFirstTz => PathResult::First(None),
        JsonFunction::PathMatchTz => PathResult::Match(None),
        _ => unreachable!("path function dispatch selects a path function"),
    }
}

enum PathResult {
    Exists(bool),
    Match(Option<bool>),
    Array(Vec<serde_json::Value>),
    First(Option<serde_json::Value>),
}

fn json_item(value: sql_json_path::json::Cow<'_, serde_json::Value>) -> serde_json::Value {
    value.into_owned()
}

fn document_text_bytes(value: &Value, other: usize) -> Result<usize, CassieError> {
    match value {
        Value::String(text) => Ok(text.len()),
        Value::Json(value) => serialized_json_bytes(value),
        _ => Ok(other),
    }
}

fn document_arg(
    value: &Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<
    (
        serde_json::Value,
        Option<cassie_runtime::accounted::Accounted<serde_json::Value>>,
    ),
    QueryError,
> {
    match value {
        Value::Json(value) => Ok((value.clone(), None)),
        Value::String(value) => {
            if let Some(controls) = controls {
                let parsed = cassie_runtime::accounted::json_arena::parse_value_in_reserved_memory(
                    value.as_bytes(),
                    controls,
                )
                .map_err(|error| value_parse_error(error, value.as_bytes()))?;
                return Ok((parsed, None));
            }
            let parsed = cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
                value.as_bytes(),
                None,
            )
            .map_err(|error| value_parse_error(error, value.as_bytes()))?;
            Ok((parsed.get().clone(), Some(parsed)))
        }
        _ => Err(CassieError::Execution("JSONPATH functions require JSON values".into()).into()),
    }
}

fn value_parse_error(
    error: cassie_runtime::accounted::json_arena::ValueParseError,
    input: &[u8],
) -> QueryError {
    match error {
        cassie_runtime::accounted::json_arena::ValueParseError::Invalid => {
            CassieError::Execution(cassie_runtime::accounted::json_arena::syntax_error(input))
                .into()
        }
        cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => error.into(),
    }
}

fn string_arg<'a>(value: &'a Value, type_name: &str) -> Result<&'a str, QueryError> {
    match value {
        Value::String(value) => Ok(value),
        _ => Err(CassieError::Execution(format!("JSONPATH function requires {type_name}")).into()),
    }
}

fn path_error(error: &sql_json_path::EvalError) -> QueryError {
    if matches!(error, sql_json_path::EvalError::ExpectSingleBoolean) {
        return CassieError::TypeInput(crate::types::extended::TypeInputError::new(
            "22038",
            error.to_string(),
        ))
        .into();
    }
    CassieError::Execution(error.to_string()).into()
}

fn timezone_offset(
    controls: Option<&QueryExecutionControls>,
) -> Result<chrono::FixedOffset, QueryError> {
    let east = controls
        .and_then(QueryExecutionControls::temporal_session)
        .map_or(0, |session| session.zone.offset_at(session.statement_start));
    chrono::FixedOffset::east_opt(east).ok_or_else(|| {
        CassieError::InvalidParameterValue("JSONPATH timezone offset is out of range".into()).into()
    })
}

fn substitute_variables(path: &str, variables: &serde_json::Value) -> Result<String, QueryError> {
    let mut output = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    let mut quoted = false;
    while let Some(ch) = chars.next() {
        if ch == '"' {
            quoted = !quoted;
            output.push(ch);
            continue;
        }
        if ch == '\\' && quoted {
            output.push(ch);
            if let Some(escaped) = chars.next() {
                output.push(escaped);
            }
            continue;
        }
        if ch == '$' && !quoted && chars.peek().is_some_and(|next| is_variable_start(*next)) {
            let mut name = String::new();
            while chars.peek().is_some_and(|next| is_variable_part(*next)) {
                name.push(chars.next().expect("peeked JSONPATH variable character"));
            }
            let value = variables
                .as_object()
                .and_then(|object| object.get(&name))
                .ok_or_else(|| {
                    CassieError::InvalidParameterValue(format!(
                        "could not find JSONPATH variable \"{name}\""
                    ))
                })?;
            output.push_str(
                &serde_json::to_string(value)
                    .map_err(|error| CassieError::Execution(error.to_string()))?,
            );
            continue;
        }
        output.push(ch);
    }
    Ok(output)
}

fn is_variable_start(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphabetic()
}

fn is_variable_part(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphanumeric()
}

fn path_match(
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    if args.len() != 2 {
        return Err(QueryError::General("invalid jsonb_path_match arity".into()));
    }
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    let left = super::super::scalar_from_value(&args[0]);
    let right = super::super::scalar_from_value(&args[1]);
    match evaluate_path(&left, &right, false, controls)? {
        ScalarValue::Bool(value) => Ok(Value::Bool(value)),
        ScalarValue::Null => Ok(Value::Null),
        _ => unreachable!("JSONPATH match returns boolean or NULL"),
    }
}

fn evaluate_path(
    left: &ScalarValue,
    right: &ScalarValue,
    exists: bool,
    controls: Option<&QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(ScalarValue::Null);
    }
    let document_text = left.as_str().ok_or_else(|| {
        CassieError::Execution("JSONPATH operator requires a JSON document".into())
    })?;
    let path_text = right.as_str().ok_or_else(|| {
        CassieError::Execution("JSONPATH operator requires a JSONPATH value".into())
    })?;
    let document = cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
        document_text.as_bytes(),
        controls,
    )
    .map_err(|error| value_parse_error(error, document_text.as_bytes()))?;
    let path = sql_json_path::JsonPath::new(path_text)
        .map_err(|error| CassieError::Parse(error.to_string()))?;
    if exists {
        return match path.exists(document.get()) {
            Ok(value) => Ok(ScalarValue::Bool(value)),
            Err(error) if error.can_silent() => Ok(ScalarValue::Null),
            Err(error) => Err(CassieError::Execution(error.to_string()).into()),
        };
    }
    let result = match path.query(document.get()) {
        Ok(result) => result,
        Err(error) if error.can_silent() => return Ok(ScalarValue::Null),
        Err(error) => return Err(CassieError::Execution(error.to_string()).into()),
    };
    match result.as_slice() {
        [value] if value.as_ref().is_null() => Ok(ScalarValue::Null),
        [value] => value
            .as_ref()
            .as_bool()
            .map(ScalarValue::Bool)
            .ok_or_else(|| path_error(&sql_json_path::EvalError::ExpectSingleBoolean)),
        _ => Err(path_error(&sql_json_path::EvalError::ExpectSingleBoolean)),
    }
}

fn extract(
    args: &[Value],
    binary: bool,
    as_text: bool,
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Result<Value, QueryError> {
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    if let [document, Value::Array(path)] = args {
        return extract_segments(
            document,
            path.elements(),
            true,
            binary,
            as_text,
            controls,
            owner,
        );
    }
    if args.len() < 2 {
        return Err(
            CassieError::Execution("function json_extract_path() does not exist".into()).into(),
        );
    }
    extract_segments(
        &args[0],
        &args[1..],
        false,
        binary,
        as_text,
        controls,
        owner,
    )
}

fn extract_segments(
    document_value: &Value,
    segments: &[Value],
    allow_empty: bool,
    binary: bool,
    as_text: bool,
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Result<Value, QueryError> {
    if segments.is_empty() && !allow_empty {
        return Err(
            CassieError::Execution("function json_extract_path() does not exist".into()).into(),
        );
    }
    if matches!(document_value, Value::Null)
        || segments.iter().any(|value| matches!(value, Value::Null))
    {
        return Ok(Value::Null);
    }
    let mut bytes = document_text_bytes(document_value, 64)?;
    let mut decoded = decoded_document_bytes(document_value)?;
    for value in segments {
        let segment = match value {
            Value::String(text) => text.len(),
            _ => 64,
        };
        bytes = add(bytes, segment)?;
        decoded = add(
            decoded,
            cassie_runtime::accounted::json::serialized_decode_bytes(segment)?,
        )?;
    }
    let expanded = match document_value {
        Value::String(text) if binary => {
            crate::types::jsonb::input_text_len(text).map_err(CassieError::TypeInput)?
        }
        Value::Json(value) if binary => {
            crate::types::jsonb::text_len(value).map_err(CassieError::TypeInput)?
        }
        _ => bytes,
    };
    let scratch = add(mul(decoded, 2)?, mul(expanded.max(8), 8)?)?;
    let memory = controls
        .map(|controls| controls.reserve_query_memory(scratch))
        .transpose()?;
    let document = super::json_functions::json_text(document_value)?;
    let result = if let (Some(controls), Some(owner)) = (controls, owner) {
        super::super::json_delete::controlled_function_extraction(
            &document, segments, as_text, binary, controls, owner,
        )?
    } else {
        let segments = segments.iter().map(|value| match value {
            Value::String(text) => Some(text.as_str()),
            _ => None,
        });
        super::super::json_extract::evaluate_path(&document, segments, as_text, binary, controls)?
    };
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    drop(document);
    let value = match result {
        ScalarValue::Null => Value::Null,
        ScalarValue::Str(text) | ScalarValue::Json(text) => Value::String(text),
        _ => unreachable!("JSON extraction yields documents, text or NULL"),
    };
    super::json_result_owner::retain_output(
        value,
        memory,
        owner,
        controls,
        "JSON path owner uses a different query tracker",
    )
}

#[cfg(test)]
mod tests {
    use super::{evaluate, sql_json_exists, QueryError, Value};
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryCancellationHandle;
    use cassie_runtime::controls::QueryExecutionControls;
    use std::time::Instant;

    #[test]
    fn should_admit_finite_json_path_scratch_given_small_budgets_when_extracting_documents() {
        // Arrange
        let input = [
            Value::String(format!("{{\"a\":\"{}\"}}", "x".repeat(80))),
            Value::String("a".into()),
        ];
        let controls = |budget| {
            QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            )
        };
        let scarce = controls(1024);
        let ample = controls(131_072);
        // Act
        let denied =
            evaluate("jsonb_extract_path", &input, Some(&scarce), None).expect("finite path");
        let accepted =
            evaluate("jsonb_extract_path", &input, Some(&ample), None).expect("finite path");
        // Assert
        assert!(denied
            .expect_err("decode exceeds budget")
            .to_string()
            .contains("memory budget exceeded"));
        assert_eq!(
            accepted.expect("admitted extraction"),
            Value::String(format!("\"{}\"", "x".repeat(80)))
        );
        assert_eq!(scarce.current_query_memory_bytes(), 0);
        assert_eq!(ample.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_control_variadic_path_array_workspace_admission() {
        // Arrange
        let path =
            crate::types::SqlArray::from_elements(vec![crate::types::Value::String("a".into())])
                .expect("path array");
        let input = [
            Value::String(format!("{{\"a\":\"{}\"}}", "x".repeat(80))),
            Value::Array(path),
        ];
        let limits = CassieRuntimeLimits::default();
        let scarce = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1,
                ..limits.clone()
            },
            Instant::now(),
        );
        let ample = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 131_072,
                ..limits.clone()
            },
            Instant::now(),
        );
        let cancellation = QueryCancellationHandle::new();
        let canceled = QueryExecutionControls::with_cancellation(
            &limits,
            Instant::now(),
            cancellation.clone(),
        );
        cancellation.cancel();

        // Act
        let denied = evaluate("jsonb_extract_path", &input, Some(&scarce), None)
            .expect("finite variadic path");
        let accepted = evaluate("jsonb_extract_path", &input, Some(&ample), None)
            .expect("finite variadic path");
        let interrupted = evaluate("jsonb_extract_path", &input, Some(&canceled), None)
            .expect("finite variadic path");

        // Assert
        assert!(denied
            .expect_err("path scratch exceeds budget")
            .to_string()
            .contains("memory budget exceeded"));
        assert_eq!(
            accepted.expect("admitted variadic extraction"),
            Value::String(format!("\"{}\"", "x".repeat(80)))
        );
        assert!(interrupted
            .expect_err("canceled query")
            .to_string()
            .contains("cancel"));
        assert_eq!(scarce.current_query_memory_bytes(), 0);
        assert_eq!(ample.current_query_memory_bytes(), 0);
        assert_eq!(canceled.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_release_finite_json_path_scratch_given_parse_errors_and_cancellation_when_queries_stop(
    ) {
        // Arrange
        let limits = CassieRuntimeLimits::default();
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let cancellation = QueryCancellationHandle::new();
        let canceled = QueryExecutionControls::with_cancellation(
            &limits,
            Instant::now(),
            cancellation.clone(),
        );
        cancellation.cancel();
        let input = [Value::String("invalid".into()), Value::String("a".into())];
        // Act
        let invalid =
            evaluate("jsonb_extract_path", &input, Some(&controls), None).expect("finite path");
        let interrupted =
            evaluate("jsonb_extract_path", &input, Some(&canceled), None).expect("finite path");
        // Assert
        assert!(invalid.is_err());
        assert!(interrupted
            .expect_err("canceled query")
            .to_string()
            .contains("cancel"));
        assert_eq!(controls.current_query_memory_bytes(), 0);
        assert_eq!(canceled.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_preserve_json_exists_control_failures_given_false_on_error() {
        // Arrange
        let limits = CassieRuntimeLimits::default();
        let scarce = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1,
                ..limits.clone()
            },
            Instant::now(),
        );
        let cancellation = QueryCancellationHandle::new();
        let canceled = QueryExecutionControls::with_cancellation(
            &limits,
            Instant::now(),
            cancellation.clone(),
        );
        cancellation.cancel();
        let input = [
            Value::String("{\"a\":1}".into()),
            Value::String("strict $.a[*]".into()),
            Value::String("false".into()),
        ];

        // Act
        let denied = sql_json_exists(&input, Some(&scarce));
        let interrupted = sql_json_exists(&input, Some(&canceled));

        // Assert
        assert!(matches!(
            denied,
            Err(QueryError::Cassie(
                cassie_runtime::CassieError::ResourceLimit(_)
            ))
        ));
        assert!(matches!(
            interrupted,
            Err(QueryError::Cassie(
                cassie_runtime::CassieError::QueryCanceled
            ))
        ));
        assert_eq!(scarce.current_query_memory_bytes(), 0);
        assert_eq!(canceled.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_admit_owned_json_exists_context_before_applying_false_on_error() {
        // Arrange
        let limits = CassieRuntimeLimits::default();
        let scarce = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1,
                ..limits
            },
            Instant::now(),
        );
        let input = [
            Value::Json(serde_json::json!({ "payload": "x".repeat(4096) })),
            Value::String("strict $.payload[*]".into()),
            Value::String("false".into()),
        ];

        // Act
        let denied = sql_json_exists(&input, Some(&scarce));

        // Assert
        assert!(matches!(
            denied,
            Err(QueryError::Cassie(
                cassie_runtime::CassieError::ResourceLimit(_)
            ))
        ));
        assert_eq!(scarce.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_propagate_json_exists_input_errors_given_false_on_error() {
        // Arrange
        let invalid_document = [
            Value::String("not-json".into()),
            Value::String("$.a".into()),
            Value::String("false".into()),
        ];
        let invalid_path = [
            Value::String("{}".into()),
            Value::String("not a jsonpath".into()),
            Value::String("false".into()),
        ];

        // Act
        let document_error = sql_json_exists(&invalid_document, None);
        let path_error = sql_json_exists(&invalid_path, None);

        // Assert
        assert!(document_error.is_err());
        assert!(path_error.is_err());
    }
}

#[cfg(test)]
mod expansion_tests {
    use super::{evaluate, Value};
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryExecutionControls;
    use std::time::Instant;

    #[test]
    fn should_admit_expanded_json_numbers_given_compact_exponents_when_extracting_paths() {
        // Arrange
        let input = [
            Value::String("{\"a\":1e1000}".into()),
            Value::String("a".into()),
        ];
        let controls = |budget| {
            QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            )
        };
        let scarce = controls(8192);
        let ample = controls(131_072);
        // Act
        let denied =
            evaluate("jsonb_extract_path", &input, Some(&scarce), None).expect("finite path");
        let accepted =
            evaluate("jsonb_extract_path", &input, Some(&ample), None).expect("finite path");
        // Assert
        assert!(denied
            .expect_err("expanded scratch exceeds budget")
            .to_string()
            .contains("memory budget exceeded"));
        assert_eq!(
            accepted.expect("admitted expanded number"),
            Value::String(format!("1{}", "0".repeat(1000)))
        );
        assert_eq!(scarce.current_query_memory_bytes(), 0);
        assert_eq!(ample.current_query_memory_bytes(), 0);
    }
}
