//! Gives every part of a write the rows of the `WITH` queries that have run,
//! in place of the copies of their definitions.
use super::replace;
use crate::executor::execution::{LogicalCommand, QueryError};
use crate::sql::ast::{
    ArraySubscript, CommonTableExpression, Expr, InsertConflictAction, InsertSource,
    InsertStatement, MergeAction, MergeStatement, ParsedStatement, QueryStatement, SelectItem,
    SelectStatement, UpdateStatement,
};
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};

/// The rows of the definitions that have run.
#[derive(Clone, Copy)]
pub(super) struct Relations<'a> {
    /// Those of the list of the statement, or of the body, being given them.
    pub(super) own: &'a [CommonTableExpression],
    /// Those of the list around a body.
    pub(super) enclosing: &'a [CommonTableExpression],
}

/// Gives the definitions of a statement's list the rows of those that have run:
/// a copy from the enclosing list those of that list, another definition those
/// of this one.
pub(super) fn replace_listed(
    ctes: &mut [CommonTableExpression],
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    for cte in ctes {
        let relations = if cte.inherited {
            rows.enclosing
        } else {
            rows.own
        };
        replace(
            std::slice::from_mut(cte),
            relations,
            controls,
            relation_memory,
        )?;
    }
    Ok(())
}

/// Replaces the definitions that have run in every part of a write.
pub(super) fn inherit(
    command: &mut LogicalCommand,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    match command {
        LogicalCommand::Insert(insert) => {
            inherit_insert(insert, rows, controls, relation_memory)?;
        }
        LogicalCommand::Update(update) => {
            inherit_update(update, rows, controls, relation_memory)?;
        }
        LogicalCommand::Delete(delete) => {
            delete.ctes.clear();
            if let Some(expr) = &mut delete.filter {
                nested(expr, rows, controls, relation_memory)?;
            }
            if let Some(select) = delete.using.as_mut().and_then(|using| using.query.as_mut()) {
                replace_listed(&mut select.ctes, rows, controls, relation_memory)?;
            }
            items(&mut delete.returning, rows, controls, relation_memory)?;
        }
        LogicalCommand::Merge(merge) => inherit_merge(merge, rows, controls, relation_memory)?,
        _ => {}
    }
    Ok(())
}

fn inherit_insert(
    insert: &mut InsertStatement,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    insert.ctes.clear();
    match &mut insert.source {
        InsertSource::Select(select) => {
            copied_ctes(select, rows, controls, relation_memory)?;
        }
        InsertSource::Values(values) => {
            for expr in values.iter_mut().flatten() {
                nested(expr, rows, controls, relation_memory)?;
            }
        }
    }
    if let Some(conflict) = &mut insert.on_conflict {
        for expr in conflict
            .target_expressions
            .iter_mut()
            .chain(&mut conflict.target_predicate)
        {
            nested(expr, rows, controls, relation_memory)?;
        }
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut conflict.action
        {
            for (_, expr) in assignments {
                nested(expr, rows, controls, relation_memory)?;
            }
            if let Some(expr) = filter {
                nested(expr, rows, controls, relation_memory)?;
            }
        }
        for assignment in &mut conflict.update_row_subqueries {
            statement(&mut assignment.query, rows, controls, relation_memory)?;
        }
    }
    items(&mut insert.returning, rows, controls, relation_memory)
}

fn inherit_update(
    update: &mut UpdateStatement,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    update.ctes.clear();
    for (_, expr) in &mut update.assignments {
        nested(expr, rows, controls, relation_memory)?;
    }
    for target in &mut update.array_targets {
        for subscript in &mut target.subscripts {
            match subscript {
                ArraySubscript::Index(expr) => nested(expr, rows, controls, relation_memory)?,
                ArraySubscript::Slice { lower, upper } => {
                    for expr in lower.iter_mut().chain(upper) {
                        nested(expr, rows, controls, relation_memory)?;
                    }
                }
            }
        }
    }
    if let Some(expr) = &mut update.filter {
        nested(expr, rows, controls, relation_memory)?;
    }
    for assignment in &mut update.row_subqueries {
        statement(&mut assignment.query, rows, controls, relation_memory)?;
    }
    if let Some(select) = update.from.as_mut().and_then(|from| from.query.as_mut()) {
        replace_listed(&mut select.ctes, rows, controls, relation_memory)?;
    }
    items(&mut update.returning, rows, controls, relation_memory)
}

fn inherit_merge(
    merge: &mut MergeStatement,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    merge.ctes.clear();
    if let Some(select) = merge.source.query.as_mut() {
        replace_listed(&mut select.ctes, rows, controls, relation_memory)?;
    }
    nested(&mut merge.on, rows, controls, relation_memory)?;
    for clause in &mut merge.clauses {
        if let Some(condition) = &mut clause.condition {
            nested(condition, rows, controls, relation_memory)?;
        }
        match &mut clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                for (_, expr) in assignments {
                    nested(expr, rows, controls, relation_memory)?;
                }
                for assignment in row_subqueries {
                    statement(&mut assignment.query, rows, controls, relation_memory)?;
                }
            }
            MergeAction::Insert { values, .. } => {
                for expr in values.iter_mut().flatten() {
                    nested(expr, rows, controls, relation_memory)?;
                }
            }
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    items(&mut merge.returning, rows, controls, relation_memory)
}

/// Replaces only the copies a nested query inherited: a definition of its own
/// with the same name stays. A body's definition hides one of the same name
/// from the list around it.
fn copied_ctes(
    select: &mut SelectStatement,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    let copies = select.ctes.iter().take_while(|cte| cte.inherited).count();
    for cte in &mut select.ctes[..copies] {
        let relations = if rows.own.iter().any(|own| own.name == cte.name) {
            rows.own
        } else {
            rows.enclosing
        };
        replace(
            std::slice::from_mut(cte),
            relations,
            controls,
            relation_memory,
        )?;
    }
    Ok(())
}

fn statement(
    query: &mut ParsedStatement,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    if let QueryStatement::Select(select) = &mut query.statement {
        copied_ctes(select, rows, controls, relation_memory)?;
    }
    Ok(())
}

fn nested(
    expr: &mut Expr,
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    if let Some(query) = expr.subquery_statement_mut() {
        statement(query, rows, controls, relation_memory)?;
    }
    expr.try_visit_children_mut(|child| nested(child, rows, controls, relation_memory))
}

fn items(
    items: &mut [SelectItem],
    rows: Relations<'_>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => nested(expr, rows, controls, relation_memory)?,
            SelectItem::Function { function, .. } => {
                for arg in function.expressions_mut() {
                    nested(arg, rows, controls, relation_memory)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    nested(expr, rows, controls, relation_memory)?;
                }
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
    }
    Ok(())
}
