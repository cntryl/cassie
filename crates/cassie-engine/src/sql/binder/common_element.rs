//! The type that the elements of `ARRAY[...]` have in common.
//!
//! `PostgreSQL` gives an array a length or a precision only when each element
//! has the same one. A literal has none, so it stays whole beside a column of
//! the type `varchar(3)`, and two precisions of `timestamp` have `timestamp` in
//! common.

use crate::executor::filter::temporal::arrays;
use crate::sql::ast::Expr;
use crate::types::array::{parse_sql_text_array, ParsedTextArrayElement};
use crate::types::extended::ExtendedType;
use crate::types::DataType;

/// What becomes of an array that is constructed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// Its elements are read. A `char` value beside a `text` value is a text
    /// without its trailing blanks.
    Elements,
    /// It is only written out as text, where a `char` value keeps its blanks.
    Text,
}

/// The common type of the `elements` of an array, `None` when they have none.
/// `type_of` gives the type of an element that is not a literal, `Null` when it
/// is not known.
pub(super) fn of<E>(
    elements: &[Expr],
    usage: Use,
    mut type_of: impl FnMut(&Expr) -> Result<DataType, E>,
) -> Result<Option<DataType>, E> {
    let mut common = DataType::Null;
    let mut has_literal = false;
    for element in elements {
        if matches!(element, Expr::Null | Expr::StringLiteral(_)) {
            has_literal = true;
            continue;
        }
        let Some(next) = pair(common, type_of(element)?, usage) else {
            return Ok(None);
        };
        common = next;
    }
    Ok(Some(match common {
        DataType::Null => DataType::Text,
        common if !has_literal => common,
        common if elements.iter().all(|element| fits(element, &common)) => {
            common.flattened().clone()
        }
        common => without_length(&common),
    }))
}

/// Whether an element leaves its length to an array of `char` or `bit`, whose
/// columns cannot be stored without one: a NULL does, and a literal that is as
/// long as the type says, or an array of such literals. An element that is not a
/// literal decided the type.
fn fits(element: &Expr, kind: &DataType) -> bool {
    let text = match element {
        Expr::Null => None,
        Expr::StringLiteral(text) => Some(text),
        _ => return true,
    };
    let mut innermost = kind.flattened();
    while let DataType::Array(element) = innermost {
        innermost = element.flattened();
    }
    let length = match innermost {
        DataType::Char { length } | DataType::Extended(ExtendedType::Bit { length }) => *length,
        _ => return false,
    };
    let is_as_long =
        |text: &str| u32::try_from(text.chars().count()).is_ok_and(|count| Some(count) == length);
    text.is_none_or(|text| {
        if !matches!(kind.flattened(), DataType::Array(_)) {
            return is_as_long(text);
        }
        parse_sql_text_array(text, &DataType::Text).is_ok_and(|array| {
            array.flat_elements.iter().all(|element| match element {
                ParsedTextArrayElement::SqlNull => true,
                ParsedTextArrayElement::Value(value) => value.as_str().is_some_and(is_as_long),
            })
        })
    })
}

/// The type of an array whose elements have the type `element`, which is an
/// array itself when the array has more than one dimension.
pub(super) fn array_of(mut element: DataType) -> DataType {
    while let DataType::Array(inner) = element {
        element = *inner;
    }
    DataType::Array(Box::new(element))
}

/// The type that two elements of the types `left` and `right` have in common.
pub(crate) fn pair(left: DataType, right: DataType, usage: Use) -> Option<DataType> {
    if left == right {
        return Some(left);
    }
    if let (DataType::Array(left), DataType::Array(right)) = (&left, &right) {
        return time_and_interval(left, right)
            .or_else(|| pair((**left).clone(), (**right).clone(), usage))
            .map(|element| DataType::Array(Box::new(element)));
    }
    if is_character(&left) && is_character(&right) {
        // The first type decides, since each casts to the other.
        let is_padded = usage == Use::Text && matches!(left.flattened(), DataType::Char { .. });
        return Some(if is_padded {
            DataType::Char { length: None }
        } else {
            DataType::Text
        });
    }
    let bare = without_length(&left);
    if bare == without_length(&right) {
        return Some(bare);
    }
    if is_bit_string(&left) && is_bit_string(&right) {
        // Here too each type casts to the other.
        return Some(bare);
    }
    if is_network(&left) && is_network(&right) {
        return Some(DataType::Extended(ExtendedType::Inet));
    }
    concatenated(left, right)
}

/// The element type of `left || right`, where one is an array of its type and
/// the other an array or an element.
pub(crate) fn concatenated(left: DataType, right: DataType) -> Option<DataType> {
    arrays::common_type(&left, &right)
        .or_else(|| cassie_binder::conditional::common_case_type(left, right))
}

/// `kind` without its length, precision or scale. A domain gives its base type.
fn without_length(kind: &DataType) -> DataType {
    match kind.flattened() {
        DataType::Array(element) => DataType::Array(Box::new(without_length(element))),
        DataType::Char { .. } => DataType::Char { length: None },
        DataType::Varchar { .. } => DataType::Varchar { length: None },
        DataType::Extended(ExtendedType::Numeric(_)) => {
            DataType::Extended(ExtendedType::Numeric(None))
        }
        DataType::Extended(ExtendedType::Bit { .. }) => {
            DataType::Extended(ExtendedType::Bit { length: None })
        }
        DataType::Extended(ExtendedType::VarBit { .. }) => {
            DataType::Extended(ExtendedType::VarBit { length: None })
        }
        DataType::Extended(ExtendedType::Interval { .. }) => {
            DataType::Extended(ExtendedType::Interval { typmod: -1 })
        }
        other => arrays::kind(other).map_or_else(|| other.clone(), arrays::declared),
    }
}

fn is_character(kind: &DataType) -> bool {
    matches!(
        kind.flattened(),
        DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
    )
}

fn is_bit_string(kind: &DataType) -> bool {
    matches!(
        kind.flattened(),
        DataType::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. })
    )
}

fn is_network(kind: &DataType) -> bool {
    matches!(
        kind.flattened(),
        DataType::Extended(ExtendedType::Inet | ExtendedType::Cidr)
    )
}

/// `interval` when one type is that and the other is `time`. Arrays of them have
/// this common type, although a `time` beside an `interval` has none.
fn time_and_interval(left: &DataType, right: &DataType) -> Option<DataType> {
    let is_interval = |data_type: &&DataType| {
        matches!(
            data_type.flattened(),
            DataType::Extended(ExtendedType::Interval { .. })
        )
    };
    let is_time =
        |data_type: &DataType| matches!(arrays::kind(data_type), Some(ExtendedType::Time { .. }));
    let interval = [left, right].into_iter().find(is_interval)?;
    (is_time(left) || is_time(right)).then(|| interval.clone())
}

#[cfg(test)]
#[path = "common_element_tests.rs"]
mod tests;
