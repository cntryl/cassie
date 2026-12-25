//! Counts existing statement parameter slots without type resolution.

use crate::ast::{self, ParsedStatement, QueryStatement};

#[must_use]
pub fn parameter_count<A>(statement: &ParsedStatement<A>) -> usize {
    parameter_count_query(&statement.statement)
}

fn parameter_count_query<A>(statement: &QueryStatement<A>) -> usize {
    match statement {
        QueryStatement::Explain(statement) => parameter_count(&statement.statement),
        QueryStatement::Select(statement) => parameter_count_select(statement),
        QueryStatement::Show(_)
        | QueryStatement::Set(_)
        | QueryStatement::Copy(_)
        | QueryStatement::Truncate(_)
        | QueryStatement::Transaction(_)
        | QueryStatement::SessionObject(_)
        | QueryStatement::CreateTable(_)
        | QueryStatement::DropTable(_)
        | QueryStatement::AlterTable(_)
        | QueryStatement::CreateSequence(_)
        | QueryStatement::AlterSequence(_)
        | QueryStatement::DropSequence(_)
        | QueryStatement::CreateDatabase(_)
        | QueryStatement::DropDatabase(_)
        | QueryStatement::CreateSchema(_)
        | QueryStatement::CreateView(_)
        | QueryStatement::CreateRole(_)
        | QueryStatement::AlterRole(_)
        | QueryStatement::DropRole(_)
        | QueryStatement::CommentOn(_)
        | QueryStatement::GrantDatabaseConnect(_)
        | QueryStatement::RevokeDatabaseConnect(_)
        | QueryStatement::CreateIndex(_)
        | QueryStatement::DropIndex(_)
        | QueryStatement::AlterIndex(_)
        | QueryStatement::Reindex(_)
        | QueryStatement::CreateRollup(_)
        | QueryStatement::RefreshRollup(_)
        | QueryStatement::DropRollup(_)
        | QueryStatement::CreateMaterializedProjection(_)
        | QueryStatement::RefreshMaterializedProjection(_)
        | QueryStatement::DropMaterializedProjection(_)
        | QueryStatement::CreateMaterializedView(_)
        | QueryStatement::RefreshMaterializedView(_)
        | QueryStatement::DropMaterializedView(_)
        | QueryStatement::RenameMaterializedView(_)
        | QueryStatement::AlterMaterializedProjection(_)
        | QueryStatement::DropMaterializedProjectionVersion(_)
        | QueryStatement::VerifyProjection(_)
        | QueryStatement::DiffProjection(_)
        | QueryStatement::CompareProjection(_)
        | QueryStatement::PlanRepairProjection(_)
        | QueryStatement::RepairProjection(_)
        | QueryStatement::CreateRetentionPolicy(_)
        | QueryStatement::AlterRetentionPolicy(_)
        | QueryStatement::DropRetentionPolicy(_)
        | QueryStatement::EnforceRetentionPolicy(_)
        | QueryStatement::CreateFunction(_)
        | QueryStatement::DropFunction(_)
        | QueryStatement::CreateProcedure(_)
        | QueryStatement::DropProcedure(_)
        | QueryStatement::DropView(_)
        | QueryStatement::DropSchema(_)
        | QueryStatement::AlterSchema(_)
        | QueryStatement::Extension(_)
        | QueryStatement::Type(_)
        | QueryStatement::PropertyGraph(_) => 0,
        QueryStatement::Insert(statement) => parameter_count_insert(statement),
        QueryStatement::Update(statement) => parameter_count_update(statement),
        QueryStatement::Delete(statement) => parameter_count_delete(statement),
        QueryStatement::Merge(statement) => parameter_count_merge(statement),
        QueryStatement::CallProcedure(statement) => statement
            .args
            .iter()
            .map(parameter_count_expr)
            .max()
            .unwrap_or(0),
    }
}

fn parameter_count_select<A>(statement: &ast::SelectStatement<A>) -> usize {
    let mut count =
        parameter_count_query_source(&statement.source).max(parameter_count_ctes(&statement.ctes));
    for item in &statement.projection {
        count = count.max(parameter_count_select_item(item));
    }
    if let Some(filter) = &statement.filter {
        count = count.max(parameter_count_expr(filter));
    }
    for expr in &statement.distinct_on {
        count = count.max(parameter_count_expr(expr));
    }
    for expr in &statement.group_by {
        count = count.max(parameter_count_expr(expr));
    }
    if let Some(having) = &statement.having {
        count = count.max(parameter_count_expr(having));
    }
    for order in &statement.order {
        count = count.max(parameter_count_expr(&order.expr));
    }
    for bound in statement.limit.iter().chain(&statement.offset) {
        count = count.max(parameter_count_expr(bound));
    }
    if let Some(set) = &statement.set {
        count = count.max(parameter_count_select(set.right.as_ref()));
    }
    count
}

fn parameter_count_ctes<A>(ctes: &[ast::CommonTableExpression<A>]) -> usize {
    ctes.iter()
        .map(|cte| parameter_count_cte_query(&cte.query))
        .max()
        .unwrap_or(0)
}

fn parameter_count_cte_query<A>(query: &ast::CteQuery<A>) -> usize {
    match query {
        ast::CteQuery::Simple(statement) => parameter_count_query(&statement.statement),
        ast::CteQuery::Recursive {
            base, recursive, ..
        } => {
            parameter_count_query(&base.statement).max(parameter_count_query(&recursive.statement))
        }
    }
}

fn parameter_count_query_source<A>(source: &ast::QuerySource<A>) -> usize {
    match source {
        ast::QuerySource::Values { rows } => rows
            .iter()
            .flatten()
            .map(parameter_count_expr)
            .max()
            .unwrap_or(0),

        ast::QuerySource::Aliased { source, .. } => parameter_count_query_source(source),
        ast::QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => parameter_count_query_source(source)
            .max(parameter_count_expr(rate))
            .max(repeatable.as_ref().map_or(0, parameter_count_expr)),
        ast::QuerySource::Collection(_)
        | ast::QuerySource::Cte(_)
        | ast::QuerySource::SingleRow => 0,
        ast::QuerySource::TableFunction { function, form, .. } => {
            parameter_count_function(function).max(
                form.iter()
                    .flat_map(|form| form.graph_expressions())
                    .map(parameter_count_expr)
                    .max()
                    .unwrap_or(0),
            )
        }
        ast::QuerySource::Subquery { select, .. } => parameter_count_select(select),
        ast::QuerySource::Join {
            left, right, on, ..
        } => parameter_count_query_source(left)
            .max(parameter_count_query_source(right))
            .max(parameter_count_expr(on)),
    }
}

fn parameter_count_select_item<A>(item: &ast::SelectItem<A>) -> usize {
    match item {
        ast::SelectItem::Wildcard | ast::SelectItem::Column { .. } => 0,
        ast::SelectItem::Function { function, .. } => parameter_count_function(function),
        ast::SelectItem::Expr { expr, .. } => parameter_count_expr(expr),
        ast::SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .map(parameter_count_expr)
            .chain(function.filter.as_deref().map(parameter_count_expr))
            .chain(function.partition_by.iter().map(parameter_count_expr))
            .chain(
                function
                    .order_by
                    .iter()
                    .map(|order| parameter_count_expr(&order.expr)),
            )
            .max()
            .unwrap_or(0),
    }
}

fn parameter_count_insert<A>(statement: &ast::InsertStatement<A>) -> usize {
    let mut count = parameter_count_ctes(&statement.ctes);
    if let ast::InsertSource::Values(rows) = &statement.source {
        for row in rows {
            for value in row {
                count = count.max(parameter_count_expr(value));
            }
        }
    }
    if let ast::InsertSource::Select(select) = &statement.source {
        count = count.max(parameter_count_select(select));
    }
    for target in &statement.array_targets {
        for subscript in &target.subscripts {
            let subscript_count = match subscript {
                ast::ArraySubscript::Index(index) => parameter_count_expr(index),
                ast::ArraySubscript::Slice { lower, upper } => lower
                    .iter()
                    .chain(upper.iter())
                    .map(parameter_count_expr)
                    .max()
                    .unwrap_or(0),
            };
            count = count.max(subscript_count);
        }
    }
    if let Some(on_conflict) = &statement.on_conflict {
        if let ast::InsertConflictAction::DoUpdate {
            assignments,
            filter,
            ..
        } = &on_conflict.action
        {
            count = count.max(parameter_count_assignments(
                assignments,
                &on_conflict.update_row_subqueries,
            ));
            if let Some(filter) = filter {
                count = count.max(parameter_count_expr(filter));
            }
        }
    }
    for item in &statement.returning {
        count = count.max(parameter_count_select_item(item));
    }
    count
}

fn parameter_count_assignments<A>(
    assignments: &[(String, ast::Expr<A>)],
    row_subqueries: &[ast::RowSubqueryAssignment<A>],
) -> usize {
    assignments
        .iter()
        .map(|(_, expr)| parameter_count_expr(expr))
        .chain(
            row_subqueries
                .iter()
                .map(|assignment| parameter_count(&assignment.query)),
        )
        .max()
        .unwrap_or(0)
}

/// The source as it is written, and the query that reads it once it is bound, which
/// then holds the `WITH` queries of the statement.
fn parameter_count_mutation_source<A>(source: Option<&ast::MutationSource<A>>) -> usize {
    source.map_or(0, |source| {
        let query = source.query.as_deref().map_or(0, parameter_count_select);
        parameter_count_query_source(&source.source).max(query)
    })
}

fn parameter_count_merge<A>(statement: &ast::MergeStatement<A>) -> usize {
    let mut count = parameter_count_ctes(&statement.ctes)
        .max(parameter_count_mutation_source(Some(&statement.source)))
        .max(parameter_count_expr(&statement.on));
    for clause in &statement.clauses {
        if let Some(condition) = &clause.condition {
            count = count.max(parameter_count_expr(condition));
        }
        count = count.max(match &clause.action {
            ast::MergeAction::Update {
                assignments,
                row_subqueries,
            } => parameter_count_assignments(assignments, row_subqueries),
            ast::MergeAction::Insert {
                values: Some(values),
                ..
            } => values.iter().map(parameter_count_expr).max().unwrap_or(0),
            ast::MergeAction::Insert { values: None, .. }
            | ast::MergeAction::Delete
            | ast::MergeAction::DoNothing => 0,
        });
    }
    for item in &statement.returning {
        count = count.max(parameter_count_select_item(item));
    }
    count
}

fn parameter_count_update<A>(statement: &ast::UpdateStatement<A>) -> usize {
    let mut count = parameter_count_assignments(&statement.assignments, &statement.row_subqueries)
        .max(parameter_count_mutation_source(statement.from.as_ref()))
        .max(parameter_count_ctes(&statement.ctes));
    for target in &statement.array_targets {
        for subscript in &target.subscripts {
            let subscript_count = match subscript {
                ast::ArraySubscript::Index(index) => parameter_count_expr(index),
                ast::ArraySubscript::Slice { lower, upper } => lower
                    .iter()
                    .chain(upper.iter())
                    .map(parameter_count_expr)
                    .max()
                    .unwrap_or(0),
            };
            count = count.max(subscript_count);
        }
    }
    if let Some(filter) = &statement.filter {
        count = count.max(parameter_count_expr(filter));
    }
    for item in &statement.returning {
        count = count.max(parameter_count_select_item(item));
    }
    count
}

fn parameter_count_delete<A>(statement: &ast::DeleteStatement<A>) -> usize {
    let mut count = parameter_count_mutation_source(statement.using.as_ref())
        .max(parameter_count_ctes(&statement.ctes));
    if let Some(filter) = &statement.filter {
        count = count.max(parameter_count_expr(filter));
    }
    for item in &statement.returning {
        count = count.max(parameter_count_select_item(item));
    }
    count
}

fn parameter_count_function<A>(function: &ast::FunctionCall<A>) -> usize {
    function
        .args
        .iter()
        .map(parameter_count_expr)
        .max()
        .unwrap_or(0)
}

fn parameter_count_expr<A>(expr: &ast::Expr<A>) -> usize {
    match expr {
        ast::Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            let mut count = operand
                .as_ref()
                .map_or(0, |expr| parameter_count_expr(expr));
            for (when, then) in branches {
                count = count
                    .max(parameter_count_expr(when))
                    .max(parameter_count_expr(then));
            }
            count.max(
                else_expr
                    .as_ref()
                    .map_or(0, |expr| parameter_count_expr(expr)),
            )
        }
        ast::Expr::Column(_)
        | ast::Expr::StringLiteral(_)
        | ast::Expr::NumberLiteral(_)
        | ast::Expr::IntegerLiteral(_)
        | ast::Expr::NumericLiteral(_)
        | ast::Expr::BoolLiteral(_)
        | ast::Expr::Null => 0,
        ast::Expr::Param(index) => index + 1,
        ast::Expr::RowCompare(comparison) => comparison
            .left
            .iter()
            .chain(&comparison.right)
            .map(parameter_count_expr)
            .max()
            .unwrap_or(0),
        ast::Expr::ArraySubscript { array, subscripts } => subscripts.iter().fold(
            parameter_count_expr(array),
            |count, subscript| match subscript {
                ast::ArraySubscript::Index(index) => count.max(parameter_count_expr(index)),
                ast::ArraySubscript::Slice { lower, upper } => lower
                    .iter()
                    .chain(upper)
                    .fold(count, |count, bound| count.max(parameter_count_expr(bound))),
            },
        ),
        ast::Expr::Binary { left, right, .. } => {
            parameter_count_expr(left).max(parameter_count_expr(right))
        }
        ast::Expr::IsNull { expr, .. }
        | ast::Expr::TruthTest { expr, .. }
        | ast::Expr::Not { expr }
        | ast::Expr::Cast { expr, .. }
        | ast::Expr::Collate { expr, .. }
        | ast::Expr::UnaryNumeric { expr, .. }
        | ast::Expr::IntegerNegate { expr, .. } => parameter_count_expr(expr),
        ast::Expr::InList { expr, values, .. } => values
            .iter()
            .fold(parameter_count_expr(expr), |count, value| {
                count.max(parameter_count_expr(value))
            }),
        ast::Expr::Between {
            expr, low, high, ..
        }
        | ast::Expr::Like {
            expr,
            pattern: low,
            escape: high,
            ..
        } => parameter_count_expr(expr)
            .max(parameter_count_expr(low))
            .max(parameter_count_expr(high)),
        ast::Expr::Exists(statement) => parameter_count_query(&statement.statement),
        ast::Expr::Subquery(subquery) => subquery
            .operands()
            .iter()
            .map(parameter_count_expr)
            .fold(parameter_count_query(&subquery.query.statement), usize::max),
        ast::Expr::Function(function) => parameter_count_function(function),
    }
}
