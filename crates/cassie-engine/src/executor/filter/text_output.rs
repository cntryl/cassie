//! The text that `concat`, `concat_ws`, `format` and `quote_nullable` make of
//! their arguments: the output function of each type in `PostgreSQL`, with the
//! time zone and the styles of the session.

use crate::types::extended::temporal::TemporalSession;
use crate::types::{DataType, SqlArray};

use super::{temporal, EvalContext, Expr, FunctionCall, RowAccess, ScalarValue, Value};

/// The text of a value that is not NULL, as a cast to `text` in the default
/// session gives it.
pub(super) fn cast_to_text(value: &ScalarValue) -> Option<String> {
    match value {
        ScalarValue::Bool(value) => Some(value.to_string()),
        ScalarValue::Int(value) => Some(value.to_string()),
        ScalarValue::Float(value) => Some(crate::types::float_text::format(*value)),
        ScalarValue::Str(value) | ScalarValue::Json(value) => Some(value.clone()),
        ScalarValue::Array(value) => Some(value.to_nested_json().to_string()),
        ScalarValue::Typed(value) => Some(value.text()),
        ScalarValue::Null => None,
    }
}

/// The text that a cast of an `inet` value gives. It names the netmask, which
/// the output form of a single address leaves out.
pub(super) fn netmask_text(value: &ScalarValue) -> Option<String> {
    match value {
        ScalarValue::Typed(crate::types::typed::TypedValue::Inet(address)) => Some(
            crate::types::extended::network::format_network(*address, true),
        ),
        _ => None,
    }
}

/// Replaces each argument that the function `name` writes out with its text.
/// NULL stays NULL. The format string and the separator stay as they are,
/// because both have to be text.
pub(super) fn render_arguments<R: RowAccess + ?Sized>(
    name: &str,
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
    args: &mut [Value],
) {
    let skipped = match name {
        "concat" | "quote_nullable" | "quote_literal" => 0,
        "concat_ws" | "format" => 1,
        "array_to_string" => {
            render_elements(function, row, context, args);
            return;
        }
        _ => return,
    };
    // These two quote the cast to text, which spells a boolean out.
    let spells_boolean = matches!(name, "quote_nullable" | "quote_literal");
    let mut session = None;
    for (expression, value) in function.args.iter().zip(args).skip(skipped) {
        if matches!(value, Value::Null | Value::String(_))
            || (spells_boolean && matches!(value, Value::Bool(_)))
        {
            continue;
        }
        let session = session
            .get_or_insert_with(|| temporal::session_of(temporal::context_controls(context)));
        // Only a JSON document and an array do not say what type they have.
        let declared = match (&*value, expression) {
            (Value::Json(_) | Value::Array(_), Expr::Cast { data_type, .. }) => {
                Some(data_type.clone())
            }
            (Value::Json(_) | Value::Array(_), _) => crate::executor::array_order::expression_type(
                row,
                expression,
                context.user_functions,
            ),
            _ => None,
        };
        let declared = declared.as_ref().map(DataType::flattened);
        *value = Value::String(output(value, declared, session));
    }
}

/// `array_to_string` writes a `jsonb`, date or time element as its type is
/// written.
fn render_elements<R: RowAccess + ?Sized>(
    function: &FunctionCall,
    row: &R,
    context: EvalContext<'_>,
    args: &mut [Value],
) {
    let (Some(expression), Some(Value::Array(array))) = (function.args.first(), args.first_mut())
    else {
        return;
    };
    let documents = array
        .elements()
        .iter()
        .any(|element| matches!(element, Value::Json(_)));
    let first = array.elements().iter().find(|element| !element.is_null());
    // The stored text of a date or time starts with a digit.
    let times = matches!(
        first,
        Some(Value::String(text)) if text.starts_with(|c: char| c.is_ascii_digit())
    );
    if !documents && !times {
        return;
    }
    let declared = match expression {
        Expr::Cast { data_type, .. } => Some(data_type.clone()),
        _ => crate::executor::array_order::expression_type(row, expression, context.user_functions),
    };
    let mut element_type = declared.as_ref().map(DataType::flattened);
    while let Some(DataType::Array(inner)) = element_type {
        element_type = Some(inner.flattened());
    }
    if element_type == Some(&DataType::Jsonb) {
        for element in array.elements_mut() {
            if let Value::Json(document) = element {
                if let Ok(text) = crate::types::jsonb_format::format(document) {
                    *element = Value::String(text);
                }
            }
        }
    } else if let Some(kind) = element_type.and_then(temporal::arrays::stored_kind) {
        let session = temporal::session_of(temporal::context_controls(context));
        for element in array.elements_mut() {
            if let Value::Typed(typed) = temporal::arrays::read(element.clone(), kind) {
                *element = Value::String(typed.text_in(&session));
            }
        }
    }
}

/// The output of one value that is not NULL.
fn output(value: &Value, declared: Option<&DataType>, session: &TemporalSession) -> String {
    match value {
        Value::Bool(value) => if *value { "t" } else { "f" }.to_owned(),
        Value::Float64(value) => crate::types::float_text::format(*value),
        Value::Typed(value) => value.text_in(session),
        Value::Json(document) if declared == Some(&DataType::Jsonb) => {
            crate::types::jsonb_format::format(document).unwrap_or_else(|_| document.to_string())
        }
        Value::Array(array) => array_output(array, declared, session)
            .unwrap_or_else(|| super::functions::to_text(value)),
        other => super::functions::to_text(other),
    }
}

/// The array output of `array`, whose elements have the declared type, or the
/// type of the first element that has one.
fn array_output(
    array: &SqlArray,
    declared: Option<&DataType>,
    session: &TemporalSession,
) -> Option<String> {
    let mut element = declared;
    while let Some(DataType::Array(inner)) = element {
        element = Some(inner.flattened());
    }
    let element = element
        .filter(|element| !matches!(element, DataType::Null))
        .cloned()
        .or_else(|| {
            array
                .elements()
                .iter()
                .find_map(super::functions::array_element_type)
        })
        .unwrap_or(DataType::Text);
    crate::types::array_value::format_text_in(array, &element, session)
}
