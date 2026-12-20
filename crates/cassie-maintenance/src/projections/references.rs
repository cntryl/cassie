//! Walks projection query ASTs for the collections and functions they reference.

use cassie_sql::ast::{
    Expr, FunctionCall, QuerySource, QueryStatement, SelectItem, SelectStatement,
};

/// Lists the sorted, de-duplicated collection names a source reads from.
#[must_use]
pub fn source_collections<A>(source: &QuerySource<A>) -> Vec<String> {
    let mut out = Vec::new();
    collect_source_collections_into(source, &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect_source_collections_into<A>(source: &QuerySource<A>, out: &mut Vec<String>) {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            collect_source_collections_into(source, out);
        }
        QuerySource::Collection(name) => out.push(name.to_string()),
        QuerySource::Subquery { select, .. } => {
            collect_source_collections_into(&select.source, out);
        }
        QuerySource::Join { left, right, .. } => {
            collect_source_collections_into(left, out);
            collect_source_collections_into(right, out);
        }
        QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => {}
    }
}

/// Lists every function name referenced by a select, including set-operation
/// operands and nested subqueries, in walk order.
#[must_use]
pub fn functions_in_select<A>(select: &SelectStatement<A>) -> Vec<String> {
    let mut out = Vec::new();
    for item in &select.projection {
        collect_functions_in_select_item(item, &mut out);
    }
    if let Some(filter) = &select.filter {
        collect_functions_in_expr(filter, &mut out);
    }
    for expr in &select.group_by {
        collect_functions_in_expr(expr, &mut out);
    }
    if let Some(having) = &select.having {
        collect_functions_in_expr(having, &mut out);
    }
    for order in &select.order {
        collect_functions_in_expr(&order.expr, &mut out);
    }
    if let Some(set) = &select.set {
        out.extend(functions_in_select(&set.right));
    }
    out
}

fn collect_functions_in_select_item<A>(item: &SelectItem<A>, out: &mut Vec<String>) {
    match item {
        SelectItem::Function { function, .. } => collect_functions_in_call(function, out),
        SelectItem::Expr { expr, .. } => collect_functions_in_expr(expr, out),
        SelectItem::WindowFunction { function, .. } => {
            out.push(function.name.clone());
            for arg in function.args.iter().chain(function.filter.as_deref()) {
                collect_functions_in_expr(arg, out);
            }
            for expr in &function.partition_by {
                collect_functions_in_expr(expr, out);
            }
            for order in &function.order_by {
                collect_functions_in_expr(&order.expr, out);
            }
        }
        SelectItem::Wildcard | SelectItem::Column { .. } => {}
    }
}

fn collect_functions_in_expr<A>(expr: &Expr<A>, out: &mut Vec<String>) {
    match expr {
        Expr::Function(function) => collect_functions_in_call(function, out),
        Expr::Exists(statement) => {
            if let QueryStatement::Select(select) = &statement.statement {
                out.extend(functions_in_select(select));
            }
        }
        Expr::Subquery(subquery) => {
            if let QueryStatement::Select(select) = &subquery.query.statement {
                out.extend(functions_in_select(select));
            }
            expr.for_each_child(|child| collect_functions_in_expr(child, out));
        }
        _ => expr.for_each_child(|child| collect_functions_in_expr(child, out)),
    }
}

fn collect_functions_in_call<A>(function: &FunctionCall<A>, out: &mut Vec<String>) {
    out.push(function.name.clone());
    for arg in function.expressions() {
        collect_functions_in_expr(arg, out);
    }
}
