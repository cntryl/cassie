//! The parts of a filter that storage can apply to stored values without the
//! SQL evaluator.
//!
//! Storage compares a constant with a stored value as they are. The text of an
//! `interval` or `inet` can spell an equal value in another way, so a filter on
//! such a column stays with the evaluator. A `timestamptz` has one stored text,
//! and a constant that already has that form can be compared.

use super::{is_row_id_column, scan, BinaryOp, Expr, Value};
use crate::types::extended::index_key::{is_canonical_timestamptz, is_keyed_by_date};
use crate::types::DataType;

/// The type of a column of the scanned table.
pub(in crate::executor::execution) type ColumnType<'a> = &'a dyn Fn(&str) -> Option<DataType>;

/// Whether comparing the stored value of `field` with a constant as it is
/// written gives the answer SQL gives. The binder already rewrote a constant of
/// the listed types to the one text its type stores. A number is compared as a
/// number only with a column stored as one: `numeric` and `real` are text.
fn compares_as_stored(
    field: &str,
    constant: &serde_json::Value,
    column_type: ColumnType<'_>,
) -> bool {
    if constant.is_number() {
        return column_type(field).is_some_and(|data_type| is_stored_as_number(&data_type));
    }
    !constant.is_string()
        || column_type(field).is_some_and(|data_type| {
            let is_timestamptz = matches!(
                data_type.flattened(),
                DataType::Extended(crate::types::extended::ExtendedType::TimestampTz { .. })
            );
            if is_timestamptz {
                return is_canonical_timestamptz(constant);
            }
            matches!(
                data_type.flattened(),
                DataType::Text
                    | DataType::Varchar { .. }
                    | DataType::Name
                    | DataType::Char { .. }
                    | DataType::Uuid
                    | DataType::Bytea
                    | DataType::Date
                    | DataType::Time
                    | DataType::Timestamp
                    | DataType::Json
                    | DataType::Jsonb
            )
        })
}

fn holds_dates(field: &str, column_type: ColumnType<'_>) -> bool {
    column_type(field).is_some_and(|data_type| is_keyed_by_date(&data_type))
}

fn is_stored_as_number(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::ObjectId(_)
    )
}

pub(in crate::executor::execution) fn projected_scan_pushdown_filter(
    expr: &Expr,
    column_type: ColumnType<'_>,
) -> Option<scan::ProjectedDocumentFilter> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expr
    else {
        return None;
    };

    let ((Expr::Column(field), literal) | (literal, Expr::Column(field))) =
        (left.as_ref(), right.as_ref())
    else {
        return None;
    };
    if is_row_id_column(field) {
        return None;
    }
    let value = projected_pushdown_literal(literal)?;
    let constant = match &value {
        Value::String(text) => serde_json::Value::String(text.clone()),
        _ => serde_json::Value::Null,
    };
    compares_as_stored(field, &constant, column_type).then(|| scan::ProjectedDocumentFilter {
        field: field.clone(),
        value,
    })
}

fn projected_pushdown_literal(expr: &Expr) -> Option<Value> {
    match expr {
        Expr::StringLiteral(value) if is_json_shaped_string(value) => None,
        Expr::StringLiteral(value) => Some(Value::String(value.clone())),
        Expr::BoolLiteral(value) => Some(Value::Bool(*value)),
        _ => None,
    }
}

pub(in crate::executor::execution) fn column_batch_scan_filter(
    expr: &Expr,
    column_type: ColumnType<'_>,
) -> Option<cassie_storage::adapter::ColumnBatchScanFilter> {
    let mut predicates = Vec::new();
    collect_column_batch_predicates(expr, column_type, &mut predicates)?;
    (!predicates.is_empty())
        .then_some(cassie_storage::adapter::ColumnBatchScanFilter { predicates })
}

fn collect_column_batch_predicates(
    expr: &Expr,
    column_type: ColumnType<'_>,
    predicates: &mut Vec<cassie_storage::adapter::ColumnBatchScanPredicate>,
) -> Option<()> {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_column_batch_predicates(left, column_type, predicates)?;
            collect_column_batch_predicates(right, column_type, predicates)
        }
        Expr::Binary { left, op, right } => {
            let (field, op, value) = column_batch_binary_predicate(left, op, right)?;
            if !compares_as_stored(&field, &value, column_type) {
                return None;
            }
            let dated = holds_dates(&field, column_type);
            predicates.push(cassie_storage::adapter::ColumnBatchScanPredicate {
                field,
                op,
                value: Some(value),
                dated,
            });
            Some(())
        }
        Expr::Between {
            expr,
            low,
            high,
            negated: false,
            symmetric: false,
        } => {
            let Expr::Column(field) = expr.as_ref() else {
                return None;
            };
            if is_row_id_column(field) {
                return None;
            }
            if matches!(low.as_ref(), Expr::Null) || matches!(high.as_ref(), Expr::Null) {
                return None;
            }
            let (low, high) = (column_batch_literal(low)?, column_batch_literal(high)?);
            if !compares_as_stored(field, &low, column_type)
                || !compares_as_stored(field, &high, column_type)
            {
                return None;
            }
            let dated = holds_dates(field, column_type);
            predicates.push(cassie_storage::adapter::ColumnBatchScanPredicate {
                field: field.clone(),
                op: cassie_storage::adapter::ColumnBatchScanOp::Gte,
                value: Some(low),
                dated,
            });
            predicates.push(cassie_storage::adapter::ColumnBatchScanPredicate {
                field: field.clone(),
                op: cassie_storage::adapter::ColumnBatchScanOp::Lte,
                value: Some(high),
                dated,
            });
            Some(())
        }
        Expr::IsNull { expr, negated } => {
            let Expr::Column(field) = expr.as_ref() else {
                return None;
            };
            if is_row_id_column(field) {
                return None;
            }
            predicates.push(cassie_storage::adapter::ColumnBatchScanPredicate {
                field: field.clone(),
                op: if *negated {
                    cassie_storage::adapter::ColumnBatchScanOp::IsNotNull
                } else {
                    cassie_storage::adapter::ColumnBatchScanOp::IsNull
                },
                value: None,
                dated: false,
            });
            Some(())
        }
        _ => None,
    }
}

fn column_batch_binary_predicate(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
) -> Option<(
    String,
    cassie_storage::adapter::ColumnBatchScanOp,
    serde_json::Value,
)> {
    match (left, right) {
        (Expr::Column(field), literal) if !is_row_id_column(field) => {
            let value = column_batch_literal(literal)?;
            let scan_op = column_batch_scan_op(op)?;
            (!value.is_null()).then_some((field.clone(), scan_op, value))
        }
        (literal, Expr::Column(field)) if !is_row_id_column(field) => {
            let value = column_batch_literal(literal)?;
            let scan_op = reverse_column_batch_scan_op(op)?;
            (!value.is_null()).then_some((field.clone(), scan_op, value))
        }
        _ => None,
    }
}

fn column_batch_scan_op(op: &BinaryOp) -> Option<cassie_storage::adapter::ColumnBatchScanOp> {
    match op {
        BinaryOp::Eq => Some(cassie_storage::adapter::ColumnBatchScanOp::Eq),
        BinaryOp::Lt => Some(cassie_storage::adapter::ColumnBatchScanOp::Lt),
        BinaryOp::Lte => Some(cassie_storage::adapter::ColumnBatchScanOp::Lte),
        BinaryOp::Gt => Some(cassie_storage::adapter::ColumnBatchScanOp::Gt),
        BinaryOp::Gte => Some(cassie_storage::adapter::ColumnBatchScanOp::Gte),
        _ => None,
    }
}

fn reverse_column_batch_scan_op(
    op: &BinaryOp,
) -> Option<cassie_storage::adapter::ColumnBatchScanOp> {
    match op {
        BinaryOp::Eq => Some(cassie_storage::adapter::ColumnBatchScanOp::Eq),
        BinaryOp::Lt => Some(cassie_storage::adapter::ColumnBatchScanOp::Gt),
        BinaryOp::Lte => Some(cassie_storage::adapter::ColumnBatchScanOp::Gte),
        BinaryOp::Gt => Some(cassie_storage::adapter::ColumnBatchScanOp::Lt),
        BinaryOp::Gte => Some(cassie_storage::adapter::ColumnBatchScanOp::Lte),
        _ => None,
    }
}

fn column_batch_literal(expr: &Expr) -> Option<serde_json::Value> {
    match expr {
        Expr::StringLiteral(value) if is_json_shaped_string(value) => None,
        Expr::StringLiteral(value) => Some(serde_json::Value::String(value.clone())),
        Expr::BoolLiteral(value) => Some(serde_json::Value::Bool(*value)),
        Expr::NumberLiteral(value) => {
            serde_json::Number::from_f64(*value).map(serde_json::Value::Number)
        }
        Expr::IntegerLiteral(value) => Some(serde_json::Value::Number((*value).into())),
        Expr::Null => Some(serde_json::Value::Null),
        _ => None,
    }
}

fn is_json_shaped_string(value: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(value).is_ok()
}
