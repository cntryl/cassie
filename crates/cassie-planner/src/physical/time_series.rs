use super::{BTreeSet, BinaryOp, Expr, IndexKind, IndexMeta};
use cassie_core::catalog::scope::name_matches;

pub(super) fn selected_time_series_index<A: Clone + std::fmt::Debug>(
    collection: &str,
    filter: &Expr<A>,
    indexes: &[IndexMeta],
) -> Option<String> {
    let range_fields = range_filter_fields(filter);
    if range_fields.is_empty() {
        return None;
    }
    indexes
        .iter()
        .filter(|index| {
            name_matches(&index.collection, collection) && index.kind == IndexKind::TimeSeries
        })
        .find(|index| {
            index.normalized_fields().first().is_some_and(|field| {
                range_fields.contains(
                    &cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(field),
                )
            })
        })
        .map(|index| index.name.clone())
}

fn range_filter_fields<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> BTreeSet<String> {
    let mut fields = BTreeSet::new();
    collect_range_filter_fields(expr, &mut fields);
    fields
}

fn collect_range_filter_fields<A: Clone + std::fmt::Debug>(
    expr: &Expr<A>,
    fields: &mut BTreeSet<String>,
) {
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => {
            collect_range_filter_fields(left, fields);
            collect_range_filter_fields(right, fields);
        }
        Expr::Binary {
            left,
            op: BinaryOp::Lt | BinaryOp::Lte | BinaryOp::Gt | BinaryOp::Gte,
            right,
        } => {
            if let Expr::Column(name) = left.as_ref() {
                fields.insert(
                    cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(name),
                );
            }
            if let Expr::Column(name) = right.as_ref() {
                fields.insert(
                    cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(name),
                );
            }
        }
        Expr::Between { expr, .. } => {
            if let Expr::Column(name) = expr.as_ref() {
                fields.insert(
                    cassie_sql::column_identifier::ColumnIdentifierPath::reference_field_key(name),
                );
            }
        }
        _ => {}
    }
}
