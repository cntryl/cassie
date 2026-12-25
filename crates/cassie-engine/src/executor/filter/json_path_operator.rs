//! Evaluation for the selected JSON/JSONB SQL/JSON path operators.
use super::json_path_eval::{Error, Path, Selection};
use super::{BinaryOp, QueryError, ScalarValue};
use cassie_runtime::CassieError;

pub(super) fn evaluate(
    left: &ScalarValue,
    op: &BinaryOp,
    right: &ScalarValue,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Option<Result<ScalarValue, QueryError>> {
    let exists = match op {
        BinaryOp::JsonPathExists => true,
        BinaryOp::JsonPathMatch => false,
        _ => return None,
    };
    Some(evaluate_path(left, right, exists, controls))
}

fn evaluate_path(
    left: &ScalarValue,
    right: &ScalarValue,
    exists: bool,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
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
    .map_err(|error| match error {
        cassie_runtime::accounted::json_arena::ValueParseError::Invalid => CassieError::Execution(
            cassie_runtime::accounted::json_arena::syntax_error(document_text.as_bytes()),
        ),
        cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => error,
    })?;
    let path = Path::new(path_text).map_err(|error| CassieError::Parse(error.to_string()))?;
    let vars = serde_json::Value::Object(serde_json::Map::new());
    let selection = if exists {
        Selection::SilentExists
    } else {
        Selection::All
    };
    let values = match path.query(document.get(), &vars, None, selection, controls) {
        Ok(values) => values,
        Err(Error::Evaluation(error)) if error.can_silent() => return Ok(ScalarValue::Null),
        Err(Error::Evaluation(error)) => return Err(jsonpath_runtime_error(&error)),
        Err(Error::Query(error)) => return Err(error),
    };
    if exists {
        return Ok(ScalarValue::Bool(!values.is_empty()));
    }
    match values.as_slice() {
        [value] => Ok(value.as_bool().map_or(ScalarValue::Null, ScalarValue::Bool)),
        _ => Ok(ScalarValue::Null),
    }
}

fn jsonpath_runtime_error(error: &sql_json_path::EvalError) -> QueryError {
    let sqlstate = if error.is_structural() {
        "22039"
    } else {
        "2203B"
    };
    CassieError::from(cassie_runtime::DiagnosticError::new(
        sqlstate,
        error.to_string(),
    ))
    .into()
}
