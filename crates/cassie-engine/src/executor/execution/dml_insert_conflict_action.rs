//! The subqueries in the expressions of `DO UPDATE`. Like the rest of the
//! action they name the row being updated, by the table's name or its alias,
//! and the proposed row as `excluded`.

use std::collections::HashSet;

use super::{BatchRow, Expr, HashMap, InsertExecutionContext, QueryError, Value};
use crate::executor::execution::subquery_runs::{self, Subqueries};
use crate::executor::execution::ExistsResolutionContext;
use crate::sql::ast::ParsedStatement;
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_row_identity_column;
use cassie_runtime::{CassieError, DiagnosticError};

/// The value of `expr`, which runs a subquery, for the row being updated. The
/// subqueries read the data as it was when the statement began, or after its
/// last wait for a row. One that takes nothing from the row runs only for the
/// first of them.
pub(super) fn evaluate(
    context: &InsertExecutionContext<'_>,
    existing_row: &BatchRow,
    excluded_args: &HashMap<String, Value>,
    expr: &Expr,
) -> Result<Value, QueryError> {
    let children = super::dml_referential_actions::ChildRows::default();
    let scope = super::write_scope(context, &children);
    let address = std::ptr::from_ref(expr).addr();
    let run = context.run_once.expressions.borrow().get(&address).cloned();
    let expr = if let Some(expr) = run {
        expr
    } else {
        let expr = resolve(context, &scope, expr)?;
        let mut run = context.run_once.expressions.borrow_mut();
        run.insert(address, expr.clone());
        expr
    };
    super::super::super::dml_subqueries::evaluate_joined(
        &scope,
        &Subqueries::of_write([&expr]),
        &outer_row(context, existing_row, excluded_args),
        &expr,
    )
}

/// `expr` with the subqueries run that take nothing from the rows. Refuses a
/// name the others cannot read.
fn resolve(
    context: &InsertExecutionContext<'_>,
    scope: &super::super::super::dml_joined::ExecutionScope<'_>,
    expr: &Expr,
) -> Result<Expr, QueryError> {
    let table = target_name(context);
    let alias = context.statement.alias.as_deref();
    // Bare names are in the set so that they are not tried without the row.
    let outer_qualifiers = [String::new(), "excluded".to_string(), table]
        .into_iter()
        .chain(alias.map(str::to_ascii_lowercase))
        .collect::<HashSet<_>>();
    let expr = super::super::super::dml_subqueries::resolve_statement_subqueries_with_outer(
        scope,
        expr,
        &outer_qualifiers,
    )?;
    let mut statements = Vec::new();
    expr.any_descendant_or_self(&mut |node| {
        let resolved = matches!(node, Expr::Subquery(subquery) if subquery.outcome.is_some());
        if let Some(statement) = node.subquery_statement().filter(|_| !resolved) {
            statements.push(statement.clone());
        }
        false
    });
    for statement in &statements {
        refuse_unreadable_names(context, statement)?;
    }
    Ok(expr)
}

fn target_name(context: &InsertExecutionContext<'_>) -> String {
    crate::catalog::local_name(&context.statement.table).to_ascii_lowercase()
}

/// Whether `statement` names no column of the rows being updated or proposed.
pub(super) fn takes_nothing_from_rows(
    context: &InsertExecutionContext<'_>,
    statement: &ParsedStatement,
) -> bool {
    outer_names(context, statement).is_ok_and(|names| names.is_some_and(|names| names.is_empty()))
}

/// The columns `statement` takes from rows around it, when they are clear.
fn outer_names(
    context: &InsertExecutionContext<'_>,
    statement: &ParsedStatement,
) -> Result<Option<Vec<String>>, QueryError> {
    let (_read, _overlay) =
        crate::executor::execution::entrypoints::enter_statement_read(context.expression_controls);
    let ctes = super::super::CteContext::new();
    let search = ExistsResolutionContext {
        cassie: context.cassie,
        session: context.session,
        binding_context: None,
        cte_context: &ctes,
        user_functions: context.user_functions,
        params: context.params,
        parameter_type_oids: &[],
        controls: context.expression_controls,
        outer_row: None,
        subqueries: None,
    };
    subquery_runs::outer_names(&search, statement)
}

/// The row that a subquery takes its names of rows around it from. The target
/// and `excluded` both have each column, so none can be named without one of
/// them.
pub(super) fn outer_row(
    context: &InsertExecutionContext<'_>,
    existing_row: &BatchRow,
    excluded_args: &HashMap<String, Value>,
) -> BatchRow {
    let (values, mut aliases) =
        super::subquery_outer_row(existing_row, excluded_args, context.statement).into_parts();
    // EXCLUDED carries the target's declared types too. A null or empty array
    // cannot supply its element type from the runtime value.
    let types = existing_row.type_list().map(|existing| {
        let mut types = existing.as_ref().clone();
        types.resize(existing_row.entries().len(), crate::types::DataType::Null);
        types.extend(
            values[existing_row.entries().len()..]
                .iter()
                .map(|(name, _)| {
                    crate::executor::scan::field_data_type(Some(context.schema), name)
                        .cloned()
                        .unwrap_or(crate::types::DataType::Null)
                }),
        );
        std::sync::Arc::new(types)
    });
    for field in &context.schema.fields {
        if let Some(index) = values.iter().position(|(name, _)| name == &field.name) {
            aliases.push((format!("__cassie_ambiguous__.{}", field.name).into(), index));
        }
    }
    BatchRow::with_aliases(values, aliases).with_optional_data_types(types)
}

/// PostgreSQL refuses a column of the target that a subquery names without a
/// relation, and the name of the table where it has an alias. The hidden row
/// identity is no column.
pub(super) fn refuse_unreadable_names(
    context: &InsertExecutionContext<'_>,
    statement: &ParsedStatement,
) -> Result<(), QueryError> {
    let Some(names) = outer_names(context, statement)? else {
        // The binder refuses the ambiguous ones when the subquery runs.
        return Ok(());
    };
    let table = target_name(context);
    let alias = context.statement.alias.as_deref();
    let hidden = alias
        .is_some_and(|alias| !alias.trim_matches('"').eq_ignore_ascii_case(&table))
        .then_some(table.as_str());
    names
        .iter()
        .try_for_each(|name| refuse_name(context, name, hidden))
}

fn refuse_name(
    context: &InsertExecutionContext<'_>,
    name: &str,
    hidden: Option<&str>,
) -> Result<(), QueryError> {
    let Ok(path) = ColumnIdentifierPath::parse(name) else {
        return Ok(());
    };
    if let Some(qualifier) = path.namespace_qualifier() {
        if let Some(table) = hidden.filter(|table| qualifier.eq_ignore_ascii_case(table)) {
            let message = format!("invalid reference to FROM-clause entry for table \"{table}\"");
            return Err(CassieError::from(DiagnosticError::new("42P01", message)).into());
        }
    } else if !path.is_qualified() && is_row_identity_column(path.final_name()) {
        return Err(CassieError::UndefinedColumn(name.to_string()).into());
    } else if !path.is_qualified()
        && context
            .schema
            .fields
            .iter()
            .any(|field| path.matches_field_name(&field.name))
    {
        return Err(CassieError::AmbiguousColumn(name.to_string()).into());
    }
    Ok(())
}
