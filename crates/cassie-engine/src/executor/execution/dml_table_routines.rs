//! Functions whose bodies read tables, called by a write.
//!
//! Their subqueries run like those of the statement, so a write evaluates such
//! an expression on the path that runs subqueries. `PostgreSQL` shows a volatile
//! function the rows that the statement has written so far. These subqueries
//! read the rows as they were when it began, so a volatile function that reads
//! the written table is refused.

use std::collections::HashSet;

use super::{Expr, FunctionMeta, HashMap, QueryError};
use crate::catalog::{Catalog, ViewMeta, Volatility};
use crate::executor::filter::expression_contains_unresolved_routine_subquery;
use crate::sql::ast::{
    ArraySubscript, DeleteStatement, InsertConflictAction, InsertSource, InsertStatement, MergeAction,
    MergeStatement, SelectItem, UpdateStatement,
};

fn subscript_exprs(subscript: &ArraySubscript) -> Vec<&Expr> {
    match subscript {
        ArraySubscript::Index(index) => vec![index],
        ArraySubscript::Slice { lower, upper } => lower
            .iter()
            .chain(upper.iter())
            .collect(),
    }
}

/// Whether evaluating `expr` runs a subquery, its own or one in a function
/// that it calls.
pub(super) fn runs_subqueries(expr: &Expr, functions: &HashMap<String, FunctionMeta>) -> bool {
    crate::executor::execution::exists_correlated::contains_exists_or_routine_subquery(
        expr, functions,
    )
}

/// Whether `update` takes the path that runs subqueries.
pub(super) fn update_needs_join(
    update: &UpdateStatement,
    functions: &HashMap<String, FunctionMeta>,
) -> bool {
    super::dml_joined_update::update_is_joined(update)
        || update
            .assignments
            .iter()
            .map(|(_, value)| value)
            .chain(update.filter.iter())
            .chain(update.array_targets.iter().flat_map(|target| &target.subscripts).flat_map(subscript_exprs))
            .any(|expr| runs_subqueries(expr, functions))
}

/// Whether `delete` takes the path that runs subqueries.
pub(super) fn delete_needs_join(
    delete: &DeleteStatement,
    functions: &HashMap<String, FunctionMeta>,
) -> bool {
    super::dml_joined_update::delete_is_joined(delete)
        || delete
            .filter
            .as_ref()
            .is_some_and(|expr| runs_subqueries(expr, functions))
}

pub(super) fn check_update(
    catalog: &Catalog,
    functions: &HashMap<String, FunctionMeta>,
    update: &UpdateStatement,
) -> Result<(), QueryError> {
    let mut expressions: Vec<&Expr> = update
        .assignments
        .iter()
        .map(|(_, value)| value)
        .chain(update.filter.iter())
        .collect();
    expressions.extend(
        update
            .array_targets
            .iter()
            .flat_map(|target| &target.subscripts)
            .flat_map(subscript_exprs),
    );
    refuse_reading_the_target(
        catalog,
        functions,
        &update.table,
        expressions,
        &update.returning,
    )
}

pub(super) fn check_delete(
    catalog: &Catalog,
    functions: &HashMap<String, FunctionMeta>,
    delete: &DeleteStatement,
) -> Result<(), QueryError> {
    refuse_reading_the_target(
        catalog,
        functions,
        &delete.table,
        &delete.filter,
        &delete.returning,
    )
}

pub(super) fn check_insert(
    catalog: &Catalog,
    functions: &HashMap<String, FunctionMeta>,
    insert: &InsertStatement,
) -> Result<(), QueryError> {
    let mut expressions = Vec::new();
    // Nothing is written yet while the values of a single row are evaluated.
    if !matches!(&insert.source, InsertSource::Values(rows) if rows.len() == 1) {
        if let InsertSource::Values(rows) = &insert.source {
            expressions.extend(rows.iter().flatten());
        }
        if let Some(InsertConflictAction::DoUpdate {
            assignments,
            filter,
        }) = insert.on_conflict.as_ref().map(|conflict| &conflict.action)
        {
            expressions.extend(assignments.iter().map(|(_, value)| value));
            expressions.extend(filter);
        }
    }
    refuse_reading_the_target(
        catalog,
        functions,
        &insert.table,
        expressions,
        &insert.returning,
    )
}

pub(super) fn check_merge(
    catalog: &Catalog,
    functions: &HashMap<String, FunctionMeta>,
    merge: &MergeStatement,
) -> Result<(), QueryError> {
    let mut expressions = vec![&merge.on];
    for clause in &merge.clauses {
        expressions.extend(&clause.condition);
        match &clause.action {
            MergeAction::Update { assignments, .. } => {
                expressions.extend(assignments.iter().map(|(_, value)| value));
            }
            MergeAction::Insert { values, .. } => expressions.extend(values.iter().flatten()),
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    refuse_reading_the_target(
        catalog,
        functions,
        &merge.table,
        expressions,
        &merge.returning,
    )
}

/// Refuses a call, in what a write of `table` evaluates, of a volatile function
/// that reads `table`.
fn refuse_reading_the_target<'a>(
    catalog: &Catalog,
    functions: &HashMap<String, FunctionMeta>,
    table: &str,
    expressions: impl IntoIterator<Item = &'a Expr>,
    returning: &[SelectItem],
) -> Result<(), QueryError> {
    if functions.is_empty() {
        return Ok(());
    }
    let mut calls = Vec::new();
    let mut collect = |expr: &Expr| {
        expr.any_descendant_or_self(&mut |node| {
            if matches!(node, Expr::Function(_))
                && expression_contains_unresolved_routine_subquery(node, functions)
            {
                calls.push(node.clone());
            }
            false
        });
    };
    expressions.into_iter().for_each(&mut collect);
    for item in returning {
        match item {
            SelectItem::Expr { expr, .. } => collect(expr),
            SelectItem::Function { function, .. } => {
                collect(&Expr::Function(Box::new(function.clone())));
            }
            _ => {}
        }
    }
    if calls.is_empty() {
        return Ok(());
    }
    let views = catalog.list_views();
    let table = crate::catalog::local_name(table);
    for call in &calls {
        let Expr::Function(function) = call else {
            continue;
        };
        let mut reach = Reach {
            functions,
            views: &views,
            table: &table,
            followed: HashSet::new(),
            volatile: false,
            names_table: false,
        };
        reach.follow(&function.name);
        if reach.volatile && reach.names_table {
            return Err(refused(&function.name));
        }
    }
    Ok(())
}

/// What a function reaches through the functions and views that it names. Names
/// are matched as words of the stored text, so a column of the table's name
/// counts as the table.
struct Reach<'a> {
    functions: &'a HashMap<String, FunctionMeta>,
    views: &'a [ViewMeta],
    table: &'a str,
    followed: HashSet<String>,
    volatile: bool,
    names_table: bool,
}

impl Reach<'_> {
    fn follow(&mut self, name: &str) {
        let name = name.to_ascii_lowercase();
        if !self.followed.insert(name.clone()) {
            return;
        }
        let (functions, views) = (self.functions, self.views);
        if let Some(function) = functions.get(&name) {
            self.volatile |= function.volatility == Volatility::Volatile;
            self.read(&function.body);
        }
        for view in views {
            if crate::catalog::local_name(&view.name).eq_ignore_ascii_case(&name) {
                self.read(&view.query);
            }
        }
    }

    fn read(&mut self, sql: &str) {
        for token in cassie_ddl::sql_text_tokens::tokenize(sql) {
            if let Some(name) = token.identifier(sql) {
                self.names_table |= name.eq_ignore_ascii_case(self.table);
                self.follow(&name);
            }
        }
    }
}

fn refused(function: &str) -> QueryError {
    let message = format!(
        "function {function} is volatile and reads the table that is written, which is not supported"
    );
    cassie_runtime::CassieError::from(
        cassie_runtime::DiagnosticError::new("0A000", message)
            .with_hint("Declare it STABLE to read the rows as they were when the statement began"),
    )
    .into()
}
