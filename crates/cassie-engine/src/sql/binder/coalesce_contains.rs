//! Whether a statement holds a `COALESCE` at all.
use crate::sql::ast::{Expr, SelectItem, SelectStatement};

fn expression_contains_coalesce(expr: &Expr) -> bool {
    if let Expr::Exists(statement) = expr {
        return statement_contains_coalesce(statement);
    }
    if let Expr::Subquery(subquery) = expr {
        if statement_contains_coalesce(&subquery.query) {
            return true;
        }
    }
    matches!(expr, Expr::Function(function) if function.name.eq_ignore_ascii_case("coalesce") || cassie_binder::conditional::is_conditional(&function.name) || super::super::conditional_types::is_lcm(function))
        || expr.any_child(expression_contains_coalesce)
}

fn item_contains_coalesce(item: &SelectItem) -> bool {
    match item {
        SelectItem::Function { function, .. } => {
            function.name.eq_ignore_ascii_case("coalesce")
                || cassie_binder::conditional::is_conditional(&function.name)
                || super::super::conditional_types::is_lcm(function)
                || function.expressions().any(expression_contains_coalesce)
        }
        SelectItem::Expr { expr, .. } => expression_contains_coalesce(expr),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(&function.partition_by)
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(expression_contains_coalesce),
        _ => false,
    }
}

pub(in crate::sql::binder) fn select_contains_coalesce(select: &SelectStatement) -> bool {
    select.projection.iter().any(item_contains_coalesce)
        || select
            .filter
            .iter()
            .chain(&select.distinct_on)
            .chain(&select.group_by)
            .chain(&select.having)
            .chain(select.order.iter().map(|order| &order.expr))
            .any(expression_contains_coalesce)
        || source_contains_coalesce(&select.source)
        || select.ctes.iter().any(cte_contains_coalesce)
        || select
            .set
            .as_ref()
            .is_some_and(|set| select_contains_coalesce(&set.right))
}

fn statement_contains_coalesce(statement: &crate::sql::ast::ParsedStatement) -> bool {
    matches!(&statement.statement, crate::sql::ast::QueryStatement::Select(select) if select_contains_coalesce(select))
}

fn cte_contains_coalesce(cte: &crate::sql::ast::CommonTableExpression) -> bool {
    match &cte.query {
        crate::sql::ast::CteQuery::Simple(statement) => statement_contains_coalesce(statement),
        crate::sql::ast::CteQuery::Recursive {
            base, recursive, ..
        } => statement_contains_coalesce(base) || statement_contains_coalesce(recursive),
    }
}

fn source_contains_coalesce(source: &crate::sql::ast::QuerySource) -> bool {
    match source {
        crate::sql::ast::QuerySource::Aliased { source, .. } => source_contains_coalesce(source),
        crate::sql::ast::QuerySource::Subquery { select, .. } => select_contains_coalesce(select),
        crate::sql::ast::QuerySource::Join {
            left, right, on, ..
        } => {
            source_contains_coalesce(left)
                || source_contains_coalesce(right)
                || expression_contains_coalesce(on)
        }
        crate::sql::ast::QuerySource::TableFunction { function, .. } => {
            function.expressions().any(expression_contains_coalesce)
        }
        _ => false,
    }
}

pub(super) fn plan_contains_coalesce(plan: &crate::planner::logical::LogicalPlan) -> bool {
    if let Some(command) = &plan.command {
        let returning = match command {
            crate::planner::logical::LogicalCommand::Insert(statement) => &statement.returning,
            crate::planner::logical::LogicalCommand::Update(statement) => &statement.returning,
            crate::planner::logical::LogicalCommand::Delete(statement) => &statement.returning,
            _ => return false,
        };
        return returning.iter().any(item_contains_coalesce);
    }
    plan.projection.iter().any(item_contains_coalesce)
        || plan
            .filter
            .iter()
            .chain(&plan.distinct_on)
            .chain(&plan.group_by)
            .chain(&plan.having)
            .chain(plan.order.iter().map(|order| &order.expr))
            .any(expression_contains_coalesce)
        || source_contains_coalesce(&plan.source)
        || plan.ctes.iter().any(cte_contains_coalesce)
        || plan
            .set
            .as_ref()
            .is_some_and(|set| select_contains_coalesce(&set.right))
}
