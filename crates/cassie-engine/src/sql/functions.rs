//! Engine adapters over the SQL crate's portable builtin declarations.

mod constant_folding;
mod datum_size;
pub(crate) mod hashing;
mod inputs;
mod numeric_identity;
mod percentile_identity;
pub(crate) mod primitive_casts;
mod table;
mod unsupported_server_control;
mod unsupported_server_files;

pub use cassie_sql::registry::functions::registry;
pub(crate) use cassie_sql::registry::functions::*;
pub(crate) use constant_folding::is_immutable_scalar;
pub(crate) use datum_size::{datum_size_kind, is_column_size, DatumSizeKind};
pub(crate) use inputs::{
    aggregate_accepts_input, catalog_oid_input, has_distinct_equality, input_signature,
    FunctionInputSignature,
};
pub(crate) use numeric_identity::has_unselected_numeric;
pub(crate) use percentile_identity::percentile_function_for_column;
pub(crate) use table::catalog_table_columns;
pub(crate) use unsupported_server_control::{
    is_server_control_helper, rejection as reject_server_control,
};
pub(crate) use unsupported_server_files::rejection as reject_server_file_access;

use crate::sql::ast::{Expr, OrderExpr, SelectItem, WindowFunctionCall};

pub(crate) fn window_inputs(function: &WindowFunctionCall) -> impl Iterator<Item = &Expr> {
    function
        .args
        .iter()
        .chain(function.filter.as_deref())
        .chain(&function.partition_by)
        .chain(function.order_by.iter().map(|order| &order.expr))
}

pub(crate) fn contains_aggregate(expr: &Expr) -> bool {
    expr.any_descendant_or_self(&mut |node| {
        matches!(node, Expr::Function(function) if is_aggregate_function(&function.name))
    })
}

pub(crate) fn projection_or_order_has_aggregate(
    projection: &[SelectItem],
    order: &[OrderExpr],
) -> bool {
    projection.iter().any(|item| match item {
        SelectItem::Function { function, .. } => {
            is_aggregate_function(&function.name) || function.expressions().any(contains_aggregate)
        }
        SelectItem::Expr { expr, .. } => contains_aggregate(expr),
        SelectItem::WindowFunction { function, .. } => {
            window_inputs(function).any(contains_aggregate)
        }
        SelectItem::Wildcard | SelectItem::Column { .. } => false,
    }) || order.iter().any(|order| contains_aggregate(&order.expr))
}

#[cfg(test)]
#[path = "functions/tests.rs"]
mod tests;
