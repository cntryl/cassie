//! Searches in arrays of `CHAR(n)`.
//!
//! `PostgreSQL` compares `CHAR` values without their trailing blanks. The
//! elements of such an array are stored with the blanks that fill them up to
//! `n`, so a search reads both sides as text, which has none.

use super::super::coalesce_results::ResultTypes;
use super::super::source_bindings::cast_input;
use super::{DataType, Expr};

/// How the value beside the array is written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Search {
    /// `value = ANY(array)`, which compares a `TEXT` value as text.
    Operator,
    /// `array_position(array, value)`, which reads a `TEXT` value as an element.
    Function,
}

/// Whether `array` is an array of `CHAR` values.
pub(super) fn holds_chars(array: &Expr, types: &ResultTypes) -> bool {
    types.expression_type(array).is_some_and(|data_type| {
        matches!(data_type, DataType::Array(element)
            if matches!(element.flattened(), DataType::Char { .. }))
    })
}

/// Compares `value` with the elements of `array`, which [`holds_chars`], as
/// text without trailing blanks. A value of another type is left alone.
pub(super) fn search(value: &mut Expr, array: &mut Expr, search: Search, types: &ResultTypes) {
    if let Expr::StringLiteral(text) = value {
        *text = crate::types::char_text::canonical_char_text(text).to_owned();
    } else {
        let Some(data_type) = types.expression_type(value) else {
            return;
        };
        match data_type.flattened() {
            DataType::Text if search == Search::Operator => {}
            DataType::Char { .. } => cast_input(value, &DataType::Text, types),
            DataType::Text | DataType::Varchar { .. } => {
                cast_input(value, &DataType::Char { length: None }, types);
                cast_input(value, &DataType::Text, types);
            }
            _ => return,
        }
    }
    read_as_text(array, types);
}

/// Compares the elements of two arrays as text if both hold `CHAR` values.
pub(super) fn compare(left: &mut Expr, right: &mut Expr, types: &ResultTypes) {
    if holds_chars(left, types) && holds_chars(right, types) {
        read_as_text(left, types);
        read_as_text(right, types);
    }
}

fn read_as_text(array: &mut Expr, types: &ResultTypes) {
    cast_input(array, &DataType::Array(Box::new(DataType::Text)), types);
}
