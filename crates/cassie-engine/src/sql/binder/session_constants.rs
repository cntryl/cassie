//! Constants that a session gives their meaning, such as `'2024-01-01'` for a
//! `timestamptz`: another instant in every time zone.
//!
//! The binder leaves such a constant as text with a cast. An index needs the
//! value: `CREATE INDEX` fixes the constants of its definition, and a statement
//! fixes its own before it looks for an index that has the same condition.

use super::typed_constants::is_comparison;
use super::{DataType, Expr};
use crate::sql::ast::RowComparison;
use crate::types::extended::temporal::TemporalSession;
use crate::types::extended::ExtendedType;
use crate::types::stored_text::{follows_session, stored_text_in, stored_text_in_every_session};
use crate::types::{SqlArray, Value};

/// Whether `expression` has a constant that sessions can read differently.
pub(crate) fn contains_session_constant(expression: &Expr) -> bool {
    expression.any_descendant_or_self(&mut |expression| session_constant(expression).is_some())
}

/// `expression` with the value that every constant has in `session`, written so
/// that all sessions read the same. `None` when `session` cannot read one.
///
/// A constant that is compared with a value of its own type is plain text, as
/// the binder writes a constant that already meant the same everywhere.
pub(crate) fn fix_session_constants(
    expression: &Expr,
    session: &TemporalSession,
    type_of: &dyn Fn(&Expr) -> Option<DataType>,
) -> Option<Expr> {
    Reader { session, type_of }.fixed(expression)
}

struct Reader<'a> {
    session: &'a TemporalSession,
    type_of: &'a dyn Fn(&Expr) -> Option<DataType>,
}

impl Reader<'_> {
    fn fixed(&self, expression: &Expr) -> Option<Expr> {
        if let Some((text, data_type)) = session_constant(expression) {
            return self.constant(expression, text, data_type);
        }
        let boxed = |expression: Option<Expr>| expression.map(Box::new);
        Some(match expression {
            Expr::Binary { left, op, right } if is_comparison(op) => Expr::Binary {
                left: boxed(self.compared(left, right))?,
                op: op.clone(),
                right: boxed(self.compared(right, left))?,
            },
            Expr::Between {
                expr,
                low,
                high,
                negated,
                symmetric,
            } => Expr::Between {
                expr: boxed(self.fixed(expr))?,
                low: boxed(self.compared(low, expr))?,
                high: boxed(self.compared(high, expr))?,
                negated: *negated,
                symmetric: *symmetric,
            },
            Expr::InList {
                expr,
                values,
                negated,
            } => Expr::InList {
                expr: boxed(self.fixed(expr))?,
                values: values
                    .iter()
                    .map(|value| self.compared(value, expr))
                    .collect::<Option<_>>()?,
                negated: *negated,
            },
            Expr::RowCompare(comparison) => {
                let side = |own: &[Expr], other: &[Expr]| {
                    own.iter()
                        .zip(other)
                        .map(|(own, other)| self.compared(own, other))
                        .collect::<Option<Vec<_>>>()
                };
                Expr::RowCompare(Box::new(RowComparison {
                    left: side(&comparison.left, &comparison.right)?,
                    op: comparison.op,
                    right: side(&comparison.right, &comparison.left)?,
                }))
            }
            _ => {
                let mut is_complete = true;
                let fixed = expression.map_children(|child| {
                    self.fixed(child).unwrap_or_else(|| {
                        is_complete = false;
                        Expr::Null
                    })
                });
                return is_complete.then_some(fixed);
            }
        })
    }

    /// `operand`, which is compared with `other`.
    fn compared(&self, operand: &Expr, other: &Expr) -> Option<Expr> {
        let text = session_constant(operand)
            .filter(|(_, data_type)| compares_as_text(data_type))
            .filter(|(_, data_type)| {
                (self.type_of)(other).is_some_and(|other| is_same_kind(&other, data_type))
            });
        match text {
            Some((text, data_type)) => {
                stored_text_in(text, data_type, self.session).map(Expr::StringLiteral)
            }
            None => self.fixed(operand),
        }
    }

    fn constant(&self, expression: &Expr, text: &str, data_type: &DataType) -> Option<Expr> {
        let text = match data_type.flattened() {
            DataType::Array(element) => self.array(text, element)?,
            data_type => stored_text_in(text, data_type, self.session)?,
        };
        Some(match expression {
            Expr::Cast {
                data_type,
                source_type,
                identity,
                ..
            } => Expr::Cast {
                expr: Box::new(Expr::StringLiteral(text)),
                data_type: data_type.clone(),
                source_type: source_type.clone(),
                identity: *identity,
            },
            _ => expression.clone(),
        })
    }

    fn array(&self, text: &str, element: &DataType) -> Option<String> {
        let mut array = array_of_texts(text)?;
        for item in array.elements_mut() {
            if let Value::String(text) = item {
                *text = stored_text_in(text, element, self.session)?;
            }
        }
        match crate::executor::filter::cast_value(&Value::Array(array), &DataType::Text) {
            Ok(Value::String(text)) => Some(text),
            _ => None,
        }
    }
}

/// The text and the type of a constant that sessions can read differently.
fn session_constant(expression: &Expr) -> Option<(&str, &DataType)> {
    let Expr::Cast {
        expr, data_type, ..
    } = expression
    else {
        return None;
    };
    let Expr::StringLiteral(text) = expr.as_ref() else {
        return None;
    };
    let means_the_same = match data_type.flattened() {
        DataType::Array(element) if follows_session(element) => {
            array_of_texts(text).is_some_and(|array| {
                array.elements().iter().all(|item| match item {
                    Value::String(text) => stored_text_in_every_session(text, element).is_some(),
                    _ => true,
                })
            })
        }
        data_type if follows_session(data_type) => {
            stored_text_in_every_session(text, data_type).is_some()
        }
        _ => true,
    };
    (!means_the_same).then_some((text, data_type))
}

fn array_of_texts(text: &str) -> Option<SqlArray> {
    let texts = DataType::Array(Box::new(DataType::Text));
    match crate::executor::filter::cast_value(&Value::String(text.to_owned()), &texts) {
        Ok(Value::Array(array)) => Some(array),
        _ => None,
    }
}

/// The types whose constants the binder writes as plain text.
fn compares_as_text(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Extended(
                ExtendedType::TimestampTz { .. }
                    | ExtendedType::TimeTz { .. }
                    | ExtendedType::Interval { .. }
            )
    )
}

/// Whether two types differ in no more than their precision.
fn is_same_kind(left: &DataType, right: &DataType) -> bool {
    match (left.flattened(), right.flattened()) {
        (DataType::Extended(left), DataType::Extended(right)) => {
            std::mem::discriminant(left) == std::mem::discriminant(right)
        }
        (left, right) => left == right,
    }
}

#[cfg(test)]
#[path = "session_constants_tests.rs"]
mod tests;
