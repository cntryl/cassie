//! Built-in function adapters over the SQL crate's portable builtin declarations.

pub use cassie_sql::registry::functions::*;

mod constant_folding;
mod datum_size;
pub mod hashing;
mod inputs;
mod numeric_identity;
mod percentile_identity;
pub mod primitive_casts;
pub mod series_signature;
mod table;
pub mod timetz_format_signature;
mod unsupported_server_control;
mod unsupported_server_files;

pub use cassie_sql::registry::functions::registry;

pub use constant_folding::is_immutable_scalar;
pub use datum_size::{datum_size_kind, is_column_size, DatumSizeKind};
pub use inputs::{
    aggregate_accepts_input, catalog_oid_input, has_distinct_equality, input_signature,
    FunctionInputSignature,
};
pub use numeric_identity::has_unselected_numeric;
pub use percentile_identity::percentile_function_for_column;
pub use table::catalog_table_columns;
pub use unsupported_server_control::{
    is_server_control_helper, rejection as reject_server_control,
};
pub use unsupported_server_files::rejection as reject_server_file_access;

use cassie_sql::ast::{Expr, OrderExpr, SelectItem, WindowFunctionCall};

/// Yields the direct argument, filter, partition, and ordering expressions of a window call.
#[must_use]
pub fn window_inputs<A>(function: &WindowFunctionCall<A>) -> impl Iterator<Item = &Expr<A>> {
    function
        .args
        .iter()
        .chain(function.filter.as_deref())
        .chain(&function.partition_by)
        .chain(function.order_by.iter().map(|order| &order.expr))
}

/// Reports whether an expression contains an aggregate function call.
#[must_use]
pub fn contains_aggregate<A>(expr: &Expr<A>) -> bool {
    expr.any_descendant_or_self(&mut |node| {
        matches!(node, Expr::Function(function) if is_aggregate_function(&function.name))
    })
}

/// Reports whether a projection or ordering list contains an aggregate.
#[must_use]
pub fn projection_or_order_has_aggregate<A>(
    projection: &[SelectItem<A>],
    order: &[OrderExpr<A>],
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
