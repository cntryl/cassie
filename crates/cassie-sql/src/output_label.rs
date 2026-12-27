//! PostgreSQL's names for output columns without an alias.

use crate::ast::{ARRAY_CONSTRUCTOR_FUNCTION, NAMED_ROW_FUNCTION, ROW_CONSTRUCTOR_FUNCTION};

/// The name PostgreSQL gives a column that holds a call of `function`, or `None`
/// for internal syntax whose column is not named after a function.
#[must_use]
pub fn function_label(function: &str) -> Option<String> {
    if function == ARRAY_CONSTRUCTOR_FUNCTION {
        return Some("array".to_owned());
    }
    if function == ROW_CONSTRUCTOR_FUNCTION || function == NAMED_ROW_FUNCTION {
        return Some("row".to_owned());
    }
    if function.starts_with("__cassie_") || function.contains('"') {
        return None;
    }
    // Internal names of SQL/JSON syntax.
    match function {
        "_cassie_json_exists" => return Some("json_exists".to_owned()),
        "_cassie_json_value" => return Some("json_value".to_owned()),
        "_cassie_json_query" => return Some("json_query".to_owned()),
        "_cassie_json_input" => return Some("json".to_owned()),
        "_cassie_is_json" => return Some("?column?".to_owned()),
        _ => {}
    }
    let local = function.rsplit('.').next().unwrap_or(function);
    Some(if local.eq_ignore_ascii_case("trim") {
        "btrim".to_owned()
    } else {
        local.to_ascii_lowercase()
    })
}
