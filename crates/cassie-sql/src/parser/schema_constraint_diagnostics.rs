//! Fixed guidance for recognized table-constraint clauses.

use super::SqlError;

pub(super) fn primary_key_timing_error(raw: &str, error: SqlError) -> SqlError {
    if error.message() != "unsupported tokens after field list"
        && !error
            .message()
            .starts_with("unsupported constraint index option '")
    {
        return error;
    }
    let Some((_, end)) =
        crate::parser::clauses::find_top_level_keyword_span(raw, 0, " primary key ")
    else {
        return error;
    };
    let list_start = crate::parser::lexical::separator_end(raw, end);
    let Some(close) = crate::parser::lexical::matching_paren(raw, list_start) else {
        return error;
    };
    let start = crate::parser::lexical::separator_end(raw, close + 1);
    let clause = if crate::parser::lexical::pattern_end(raw, start, "deferrable").is_some() {
        "DEFERRABLE"
    } else if crate::parser::lexical::pattern_end(raw, start, "initially").is_some() {
        "INITIALLY"
    } else {
        return error;
    };
    SqlError::unsupported(format!("{clause} timing on a primary key"))
        .with_position(start)
        .with_guidance(
            "Cassie checks primary keys immediately.",
            "Omit deferred constraint timing to use an immediate primary key.",
        )
}
