use super::{BinaryOp, Expr, FunctionCall, LogicalPlan, SelectItem, WindowFunctionCall};

pub(super) fn plan_uses_fulltext<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> bool {
    plan.projection.iter().any(select_item_uses_fulltext)
        || plan_expressions(plan).any(expr_uses_fulltext)
}

pub(super) fn plan_uses_vector<A: Clone + std::fmt::Debug>(plan: &LogicalPlan<A>) -> bool {
    plan.projection.iter().any(select_item_uses_vector)
        || plan_expressions(plan).any(expr_uses_vector)
}

pub(super) fn plan_expressions<A: Clone + std::fmt::Debug>(
    plan: &LogicalPlan<A>,
) -> impl Iterator<Item = &Expr<A>> {
    plan.projection
        .iter()
        .flat_map(select_item_expressions)
        .chain(plan.filter.iter())
        .chain(plan.group_by.iter())
        .chain(plan.having.iter())
        .chain(plan.order.iter().map(|order| &order.expr))
        .chain(plan.distinct_on.iter())
}

fn select_item_expressions<A: Clone + std::fmt::Debug>(item: &SelectItem<A>) -> Vec<&Expr<A>> {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => Vec::new(),
        SelectItem::Function { function, .. } => function.expressions().collect(),
        SelectItem::Expr { expr, .. } => vec![expr],
        SelectItem::WindowFunction { function, .. } => window_function_expressions(function),
    }
}

fn window_function_expressions<A: Clone + std::fmt::Debug>(
    function: &WindowFunctionCall<A>,
) -> Vec<&Expr<A>> {
    function
        .args
        .iter()
        .chain(function.filter.as_deref())
        .chain(function.partition_by.iter())
        .chain(function.order_by.iter().map(|order| &order.expr))
        .collect()
}

fn select_item_uses_fulltext<A: Clone + std::fmt::Debug>(item: &SelectItem<A>) -> bool {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => false,
        SelectItem::Function { function, .. } => function_uses_fulltext(function),
        SelectItem::Expr { expr, .. } => expr_uses_fulltext(expr),
        SelectItem::WindowFunction { function, .. } => window_function_expressions(function)
            .into_iter()
            .any(expr_uses_fulltext),
    }
}

fn select_item_uses_vector<A: Clone + std::fmt::Debug>(item: &SelectItem<A>) -> bool {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => false,
        SelectItem::Function { function, .. } => function_uses_vector(function),
        SelectItem::Expr { expr, .. } => expr_uses_vector(expr),
        SelectItem::WindowFunction { function, .. } => window_function_expressions(function)
            .into_iter()
            .any(expr_uses_vector),
    }
}

fn expr_uses_fulltext<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    match expr {
        Expr::Function(function) => function_uses_fulltext(function),
        _ => expr.any_child(expr_uses_fulltext),
    }
}

pub(super) fn function_uses_fulltext<A: Clone + std::fmt::Debug>(
    function: &FunctionCall<A>,
) -> bool {
    matches!(
        function.name.to_ascii_lowercase().as_str(),
        "search" | "search_score" | "snippet"
    ) || function.expressions().any(expr_uses_fulltext)
}

fn expr_uses_vector<A: Clone + std::fmt::Debug>(expr: &Expr<A>) -> bool {
    match expr {
        Expr::Function(function) => function_uses_vector(function),
        Expr::Binary {
            op: BinaryOp::PgvectorCosine | BinaryOp::PgvectorL2 | BinaryOp::PgvectorDot,
            ..
        } => true,
        _ => expr.any_child(expr_uses_vector),
    }
}

pub(super) fn function_uses_vector<A: Clone + std::fmt::Debug>(function: &FunctionCall<A>) -> bool {
    matches!(
        function.name.to_ascii_lowercase().as_str(),
        "vector_distance" | "vector_score" | "cosine_distance" | "dot_product"
    ) || function.expressions().any(expr_uses_vector)
}
