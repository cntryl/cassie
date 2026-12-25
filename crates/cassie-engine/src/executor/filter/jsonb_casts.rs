//! Casts of a `jsonb` number or boolean to a type of that kind. A JSON `null`
//! becomes SQL `NULL`; no other document converts.
use super::{cast_scalar, QueryError, ScalarValue};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, IntegerWidth};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::DiagnosticError;

/// `None` when the cast is none of these.
pub(super) fn cast(
    value: &ScalarValue,
    source_type: Option<&DataType>,
    target: &DataType,
    controls: Option<&QueryExecutionControls>,
) -> Option<Result<ScalarValue, QueryError>> {
    let wants_boolean = *target == DataType::Boolean;
    let wants_number = IntegerWidth::from_data_type(target).is_some()
        || matches!(
            target,
            DataType::Float | DataType::Extended(ExtendedType::Real | ExtendedType::Numeric(_))
        );
    if source_type != Some(&DataType::Jsonb) || !(wants_boolean || wants_number) {
        return None;
    }
    let (kind, number) = match value {
        ScalarValue::Null => return Some(Ok(ScalarValue::Null)),
        ScalarValue::Bool(_) => ("boolean", None),
        ScalarValue::Array(_) => ("array", None),
        ScalarValue::Int(_) | ScalarValue::Float(_) | ScalarValue::Typed(_) => {
            ("numeric", Some(value.clone()))
        }
        // A JSON string is carried as its characters.
        ScalarValue::Str(_) => ("string", None),
        ScalarValue::Json(text) => match text.trim().as_bytes() {
            b"null" => return Some(Ok(ScalarValue::Null)),
            b"true" if wants_boolean => return Some(Ok(ScalarValue::Bool(true))),
            b"false" if wants_boolean => return Some(Ok(ScalarValue::Bool(false))),
            b"true" | b"false" => ("boolean", None),
            [b'{', ..] => ("object", None),
            [b'[', ..] => ("array", None),
            [b'-' | b'0'..=b'9', ..] => ("numeric", Some(ScalarValue::Str(text.trim().into()))),
            _ => ("string", None),
        },
    };
    Some(match (value, number) {
        (ScalarValue::Bool(_), _) if wants_boolean => Ok(value.clone()),
        (_, Some(number)) if wants_number => through_numeric(&number, target, controls),
        _ => {
            let target = crate::sql::binder::pg_type_name(target);
            let message = format!("cannot cast jsonb {kind} to type {target}");
            Err(cassie_runtime::CassieError::from(DiagnosticError::new("22023", message)).into())
        }
    })
}

fn through_numeric(
    number: &ScalarValue,
    target: &DataType,
    controls: Option<&QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let numeric = DataType::Extended(ExtendedType::Numeric(None));
    cast_scalar(&cast_scalar(number, &numeric, controls)?, target, controls)
}
