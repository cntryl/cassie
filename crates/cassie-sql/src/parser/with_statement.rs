//! `WITH ... INSERT | UPDATE | DELETE`: the statement keeps its `WITH` list,
//! and every query nested in it also receives the definitions, so a
//! reference resolves to the CTE wherever the statement reads it.
use super::SqlError;
use super::{parse_statement, CommonTableExpression, Expr, ParsedStatement, QueryStatement};
use crate::ast::{InsertSource, SelectItem, SelectStatement};
use crate::with_reads::{inherit_definitions, query_reads, shadowed_outer_read};

pub(super) fn parse(
    ctes: Vec<CommonTableExpression>,
    main: &str,
) -> Result<ParsedStatement, SqlError> {
    let mut parsed = parse_statement(main)?;
    match &mut parsed.statement {
        QueryStatement::Insert(insert) => {
            if let InsertSource::Select(select) = &mut insert.source {
                prepend(select, &ctes)?;
            }
            if let InsertSource::Values(rows) = &mut insert.source {
                for expr in rows.iter_mut().flatten() {
                    nested(expr, &ctes)?;
                }
            }
            items(&mut insert.returning, &ctes)?;
            insert.ctes = ctes;
        }
        QueryStatement::Update(update) => {
            for (_, expr) in &mut update.assignments {
                nested(expr, &ctes)?;
            }
            if let Some(expr) = &mut update.filter {
                nested(expr, &ctes)?;
            }
            for assignment in &mut update.row_subqueries {
                statement(&mut assignment.query, &ctes)?;
            }
            if let Some(from) = &mut update.from {
                if let Some(select) = &mut from.query {
                    prepend(select, &ctes)?;
                }
            }
            items(&mut update.returning, &ctes)?;
            update.ctes = ctes;
        }
        QueryStatement::Delete(delete) => {
            if let Some(expr) = &mut delete.filter {
                nested(expr, &ctes)?;
            }
            if let Some(using) = &mut delete.using {
                if let Some(select) = &mut using.query {
                    prepend(select, &ctes)?;
                }
            }
            items(&mut delete.returning, &ctes)?;
            delete.ctes = ctes;
        }
        _ => {
            return Err(SqlError::syntax(
                "WITH must be followed by SELECT, INSERT, UPDATE, DELETE or MERGE".into(),
            ))
        }
    }
    Ok(parsed)
}

fn items(items: &mut [SelectItem], ctes: &[CommonTableExpression]) -> Result<(), SqlError> {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => nested(expr, ctes)?,
            SelectItem::Function { function, .. } => {
                for arg in function.expressions_mut() {
                    nested(arg, ctes)?;
                }
            }
            SelectItem::Wildcard
            | SelectItem::Column { .. }
            | SelectItem::WindowFunction { .. } => {}
        }
    }
    Ok(())
}

fn nested(expr: &mut Expr, ctes: &[CommonTableExpression]) -> Result<(), SqlError> {
    if let Some(query) = expr.subquery_statement_mut() {
        statement(query, ctes)?;
    }
    expr.try_visit_children_mut(|child| nested(child, ctes))
}

fn statement(query: &mut ParsedStatement, ctes: &[CommonTableExpression]) -> Result<(), SqlError> {
    match &mut query.statement {
        QueryStatement::Select(select) => prepend(select, ctes),
        _ => Ok(()),
    }
}

/// Gives a query nested in the write the statement's `WITH` list.
fn prepend(query: &mut SelectStatement, ctes: &[CommonTableExpression]) -> Result<(), SqlError> {
    let reads = query_reads(query, ctes)
        .into_iter()
        .map(|read| read.index)
        .collect::<Vec<_>>();
    if let Some(name) = shadowed_outer_read(&query.ctes, query.recursive, ctes, &reads) {
        return Err(SqlError::unsupported(format!(
            "WITH query \"{name}\" cannot be read here: an inner WITH list that also defines \
             the name is not supported in a write"
        )));
    }
    inherit_definitions(query, ctes);
    Ok(())
}
