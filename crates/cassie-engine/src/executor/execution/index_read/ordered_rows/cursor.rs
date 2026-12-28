//! Bound an ordered scan by the two disjoint ranges of a strict keyset cursor.

use super::{CandidateSearch, Condition, Expr, OrderedScan};
use crate::executor::execution::index_probe_canonicalization::date_probe_key;
use crate::sql::ast::{BinaryOp, RowComparisonOp};
use crate::sql::ColumnIdentifierPath;
use crate::types::extended::ExtendedType;
use crate::types::{DataType, TypedValue, Value};
use cassie_planner::physical::conditions;
use cassie_storage::adapter::{ScalarIndexBound, ScalarIndexScanRequest};

struct Key {
    column: String,
    value: serde_json::Value,
}

/// The first differing column orders the row. Equal first keys need the
/// second comparison, which is strict in the same direction.
pub(super) struct Cursor {
    first: Key,
    second: Key,
    reverse: bool,
}

impl Cursor {
    pub(super) fn find(search: &CandidateSearch<'_>, conditions: &[Condition<'_>]) -> Option<Self> {
        conditions.iter().find_map(|condition| {
            let (first, second, reverse) = match condition.expr {
                Expr::Binary {
                    left,
                    op: BinaryOp::Or,
                    right,
                } => {
                    disjunction(search, left, right).or_else(|| disjunction(search, right, left))?
                }
                Expr::RowCompare(row) => {
                    let [first, second] = row.left.as_slice() else {
                        return None;
                    };
                    let [a, b] = row.right.as_slice() else {
                        return None;
                    };
                    let reverse = match row.op {
                        RowComparisonOp::Lt => true,
                        RowComparisonOp::Gt => false,
                        _ => return None,
                    };
                    (key(search, first, a)?, key(search, second, b)?, reverse)
                }
                _ => return None,
            };
            (first.column != second.column && second.value.is_i64()).then_some(Self {
                first,
                second,
                reverse,
            })
        })
    }

    /// Neither a different range nor a nullable key may be discarded. If the
    /// index matches only the first key, the inclusive bound is still safe.
    pub(super) fn bound(&self, scan: &mut OrderedScan<'_>) {
        let request = &mut scan.request;
        let fields = scan.searched.index.normalized_fields();
        let mut keys = fields
            .iter()
            .skip(request.equality_prefix.len())
            .map(|field| ColumnIdentifierPath::stored_field_key(field));
        if request.reverse != self.reverse
            || !scan.has_every_row
            || keys.next().as_ref() != Some(&self.first.column)
        {
            return;
        }
        let (start, end) = if self.reverse {
            (&mut request.upper_bound, &request.lower_bound)
        } else {
            (&mut request.lower_bound, &request.upper_bound)
        };
        if end.is_some()
            || start
                .as_ref()
                .is_some_and(|bound| !bound.inclusive || bound.value != self.first.value)
        {
            return;
        }
        let split = scan.columns == 2 && keys.next().as_ref() == Some(&self.second.column);
        *start = Some(ScalarIndexBound {
            value: self.first.value.clone(),
            inclusive: !split,
        });
        if split {
            let mut ties = ScalarIndexScanRequest {
                equality_prefix: request.equality_prefix.clone(),
                reverse: request.reverse,
                ..ScalarIndexScanRequest::default()
            };
            ties.equality_prefix.push(self.first.value.clone());
            let bound = ScalarIndexBound {
                value: self.second.value.clone(),
                inclusive: false,
            };
            if self.reverse {
                ties.upper_bound = Some(bound);
            } else {
                ties.lower_bound = Some(bound);
            }
            scan.ties = Some(ties);
        }
    }
}

/// Match `a < x OR (a = x AND b < y)` and its ascending counterpart.
fn disjunction(
    search: &CandidateSearch<'_>,
    strict: &Expr,
    ties: &Expr,
) -> Option<(Key, Key, bool)> {
    // The candidate rewriter keeps a typed cast beside the comparison it
    // derives from that cast. Use only conjuncts required by each arm, never
    // predicates nested under another disjunction.
    let (first, op) = conditions(strict)
        .into_iter()
        .filter_map(|condition| comparison(search, condition.expr))
        .find(|(_, op)| matches!(op, BinaryOp::Lt | BinaryOp::Gt))?;
    let mut equal = false;
    let mut second = None;
    for condition in conditions(ties) {
        let Some((key, tie_op)) = comparison(search, condition.expr) else {
            continue;
        };
        if tie_op == BinaryOp::Eq && key.column == first.column && key.value == first.value {
            equal = true;
        } else if tie_op == op && key.column != first.column {
            second = Some(key);
        }
    }
    equal.then_some((first, second?, op == BinaryOp::Lt))
}

fn comparison(search: &CandidateSearch<'_>, expr: &Expr) -> Option<(Key, BinaryOp)> {
    let Expr::Binary { left, op, right } = expr else {
        return None;
    };
    if matches!(left.as_ref(), Expr::Column(_)) {
        Some((key(search, left, right)?, op.clone()))
    } else {
        Some((
            key(search, right, left)?,
            super::super::constant_bounds::reversed(op)?,
        ))
    }
}

/// Work on the typed constants already folded by the candidate rewriter.
/// An exact key must identify the same SQL value in both arms.
fn key(search: &CandidateSearch<'_>, field: &Expr, constant: &Expr) -> Option<Key> {
    let Expr::Column(column) = field else {
        return None;
    };
    let column = ColumnIdentifierPath::reference_field_key(column);
    let data_type = search.cassie.catalog.field_type(search.table, &column)?;
    let value = match (&data_type, constant) {
        (DataType::SmallInt | DataType::Int | DataType::BigInt, Expr::IntegerLiteral(n)) => {
            (*n).into()
        }
        (DataType::SmallInt | DataType::Int | DataType::BigInt, Expr::Param(index)) => {
            let Value::Int64(n) = search.params.get(*index)? else {
                return None;
            };
            (*n).into()
        }
        (DataType::Timestamp, Expr::StringLiteral(text)) => timestamp_key(search, text)?,
        (
            DataType::Timestamp,
            cast @ Expr::Cast {
                expr,
                data_type: DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }),
                ..
            },
        ) if matches!(expr.as_ref(), Expr::StringLiteral(_) | Expr::Param(_)) => {
            // Tuple folding preserves the original cast beside its implied
            // first-column range. Use the ordinary folded value, including
            // precision and session interpretation. A failed fold leaves the
            // executor to evaluate the original filter in its normal order.
            let (folded, _memory) =
                crate::executor::filter::statement_constants::statement_constant(
                    cast,
                    search.params,
                    search.controls,
                )
                .ok()??;
            match folded {
                Value::Typed(value @ TypedValue::Timestamp(_)) => {
                    date_probe_key(&data_type, &value.to_json())?
                }
                Value::String(text) => timestamp_key(search, &text)?,
                _ => return None,
            }
        }
        (DataType::Timestamp, Expr::Param(index)) => match search.params.get(*index)? {
            Value::Typed(value @ TypedValue::Timestamp(_)) => {
                date_probe_key(&data_type, &value.to_json())?
            }
            Value::String(text) => timestamp_key(search, text)?,
            _ => return None,
        },
        _ => return None,
    };
    Some(Key { column, value })
}

fn timestamp_key(search: &CandidateSearch<'_>, text: &str) -> Option<serde_json::Value> {
    let session = crate::executor::filter::temporal::session_of(Some(search.controls));
    let value = ExtendedType::Timestamp { precision: None }
        .parse_text_in(text, &session)
        .ok()?;
    date_probe_key(&DataType::Timestamp, &value.to_json())
}
