//! Stored definitions of an earlier version. Its column alias lists named the
//! hidden row identity of a table without an `id` too, and it read some names
//! in subqueries from another relation. A definition that would read other
//! columns now is refused. A check binds the stored text and keeps that
//! refusal alone; other errors are left to the statement that runs the
//! definition.

use super::{BindingContext, BoundStatement, Catalog, CteScope};
use crate::catalog::{
    FunctionMeta, MaterializedProjectionMeta, ProcedureMeta, RelationId, ViewMeta, DEFAULT_SCHEMA,
};
use crate::sql::ast::{
    Expr, FunctionCall, InsertConflictAction, InsertSource, ParsedStatement, QueryStatement,
    SelectItem,
};
use crate::types::row_identity::LEGACY_ID_COLUMN;
use cassie_runtime::CassieError;
use cassie_sql::definition_guard::DECLARED_COLUMN_LISTS_VERSION;
use std::collections::HashSet;

/// Marks the refusal among other errors of its SQLSTATE.
const OLDER: &str = "was created by an older version";

/// Refuses the stored definition that `context` checks, if it checks one. The
/// caller has found a column alias list over a hidden row identity.
pub(super) fn refuse_hidden_list(context: &BindingContext) -> Result<(), CassieError> {
    refuse(context, "read other columns through a column alias list")
}

/// Refuses the stored definition that `context` checks, if it checks one. The
/// caller has found a name in a subquery that reads another column now.
pub(super) fn refuse_other_reading(context: &BindingContext) -> Result<(), CassieError> {
    refuse(context, "read another column in a subquery")
}

fn refuse(context: &BindingContext, reading: &str) -> Result<(), CassieError> {
    let Some(definition) = context.older_definitions.last() else {
        return Ok(());
    };
    Err(cassie_runtime::DiagnosticError::new(
        "0A000",
        format!("{definition} {OLDER} and would {reading}; drop it and create it again"),
    )
    .into())
}

pub(crate) fn is_older_definition_refusal(error: &CassieError) -> bool {
    matches!(error, CassieError::Diagnostic(diagnostic) if diagnostic.message.contains(OLDER))
}

/// Refuses `view` when an earlier version created it and one of its column
/// alias lists reads other columns now.
pub(super) fn check_view(
    view: &ViewMeta,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if view.definition_semantics_version >= DECLARED_COLUMN_LISTS_VERSION {
        return Ok(());
    }
    let Some(checking) = checking(context, format!("view \"{}\"", view.name)) else {
        return Ok(());
    };
    let context = view_context(view, checking);
    let bound = match bind_stored(&view.query, catalog, &context) {
        Ok(bound) => bound,
        Err(error) if is_older_definition_refusal(&error) => return Err(error),
        Err(_) => return Ok(()),
    };
    if let QueryStatement::Select(select) = &bound.statement.statement {
        if super::relation_schema(select, catalog, &context)
            .is_ok_and(|schema| schema.fields.len() != view.schema.fields.len())
        {
            return refuse(&context, "return a different number of columns");
        }
    }
    Ok(())
}

/// Refuses to compute the rows of a materialized projection or view again, as
/// [`check_view`] refuses a view. The rows already built are still read.
pub(crate) fn check_projection(
    definition: &MaterializedProjectionMeta,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if definition.definition_semantics_version >= DECLARED_COLUMN_LISTS_VERSION {
        return Ok(());
    }
    let kind = if crate::catalog::is_sql_materialized_view(definition) {
        "materialized view"
    } else {
        "materialized projection"
    };
    let label = format!("{kind} \"{}\"", definition.name);
    let Some(checking) = checking(context, label) else {
        return Ok(());
    };
    check_query(&definition.query, catalog, &checking)
}

/// Refuses the user function of `call`, or one that it calls in turn.
pub(super) fn check_function_call(
    call: &FunctionCall,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match user_function(call, catalog, context) {
        Some(function) => check_function(&function, catalog, context),
        None => Ok(()),
    }
}

/// Refuses `$1` in a function body, which reads its arguments by name only. It
/// would read a parameter of the calling statement, or NULL.
pub(super) fn refuse_numbered_arguments(name: &str, body: &str) -> Result<(), CassieError> {
    let number = crate::sql::parser::max_positional_parameter(body);
    if number == 0 {
        return Ok(());
    }
    Err(cassie_runtime::DiagnosticError::new(
        "0A000",
        format!("parameter ${number} in the body of function '{name}' is not supported"),
    )
    .with_hint("Use the name of the argument.")
    .into())
}

/// Refuses `function`, or a user function that it calls in turn.
pub(super) fn check_function(
    function: &FunctionMeta,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if !may_be_refused(function) && !catalog.list_functions().iter().any(may_be_refused) {
        return Ok(());
    }
    let context = context.clone().for_function_body();
    walk_function(function, catalog, &context, &mut HashSet::new())
}

fn walk_function(
    function: &FunctionMeta,
    catalog: &Catalog,
    context: &BindingContext,
    seen: &mut HashSet<String>,
) -> Result<(), CassieError> {
    if !seen.insert(function.name.clone()) {
        return Ok(());
    }
    refuse_numbered_arguments(&function.name, &function.body)?;
    let Ok(body) = crate::sql::parser::parse_expression(&function.body) else {
        return Ok(());
    };
    let (mut queries, mut calls) = (Vec::new(), Vec::new());
    collect(&body, &mut queries, &mut calls);
    let label = format!("function \"{}\"", function.name);
    if let Some(checking) = checking(context, label).filter(|_| is_older(function)) {
        let arguments: HashSet<String> = function
            .args
            .iter()
            .map(|argument| crate::sql::ColumnIdentifierPath::reference_field_key(&argument.name))
            .collect();
        check_body(
            &body,
            catalog,
            &checking,
            arguments.contains(LEGACY_ID_COLUMN),
        )?;
        check_subqueries(&queries, catalog, &checking, &arguments)?;
    }
    for call in calls {
        if let Some(called) = user_function(call, catalog, context) {
            walk_function(&called, catalog, context, seen)?;
        }
    }
    Ok(())
}

pub(super) fn check_procedure(
    procedure: &ProcedureMeta,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if procedure.definition_semantics_version >= DECLARED_COLUMN_LISTS_VERSION {
        return Ok(());
    }
    let label = format!("procedure \"{}\"", procedure.name);
    let Some(checking) = checking(context, label) else {
        return Ok(());
    };
    check_query(&procedure.body, catalog, &checking)?;
    let Ok(parsed) = crate::sql::parse_statement_in_catalog(catalog, &checking, &procedure.body)
    else {
        return Ok(());
    };
    // Binding a data change leaves the subqueries of its expressions to the run.
    let (mut queries, mut calls) = (Vec::new(), Vec::new());
    collect_written(&parsed.statement, &mut queries, &mut calls);
    check_subqueries(&queries, catalog, &checking, &HashSet::new())?;
    for call in calls {
        check_function_call(call, catalog, &checking)?;
    }
    Ok(())
}

/// The context in which the query of `view` resolves names, as far as its
/// record holds the one it was created in.
pub(super) fn view_context(view: &ViewMeta, mut context: BindingContext) -> BindingContext {
    if !view.function_dependency_database.is_empty() {
        context
            .database
            .clone_from(&view.function_dependency_database);
    }
    if !view.function_dependency_search_path.is_empty() {
        context
            .search_path
            .clone_from(&view.function_dependency_search_path);
    }
    context.with_definition_relations(&view.definition_relations)
}

/// The context in which the query of the projection `collection` resolves names.
pub(super) fn projection_context(
    collection: &str,
    definition: &MaterializedProjectionMeta,
) -> BindingContext {
    let Some(relation) = RelationId::parse_canonical(collection) else {
        return BindingContext::default();
    };
    if !definition.definition_search_path.is_empty() {
        return BindingContext::scoped(
            relation.database,
            definition.definition_search_path.clone(),
        )
        .with_definition_relations(&definition.source_collections);
    }
    let mut path = vec![relation.schema.clone()];
    if !relation.schema.eq_ignore_ascii_case(DEFAULT_SCHEMA) {
        path.push(DEFAULT_SCHEMA.to_string());
    }
    BindingContext::scoped(relation.database, path)
}

/// Binds a stored query as it resolves under `context`.
pub(super) fn bind_stored(
    query: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<BoundStatement, CassieError> {
    let bind = |context: &BindingContext| {
        let parsed = crate::sql::parse_statement_in_catalog(catalog, context, query)
            .map_err(|error| CassieError::InvalidQuery(error.to_string()))?;
        super::bind_with_context(parsed, catalog, context)
    };
    match bind(context) {
        Err(error) if context.enforce_database_scope && !is_older_definition_refusal(&error) => {
            let mut unscoped = context.clone();
            unscoped.enforce_database_scope = false;
            bind(&unscoped)
        }
        bound => bound,
    }
}

/// Whether an earlier version stored `function` in a form that is refused now.
fn may_be_refused(function: &FunctionMeta) -> bool {
    is_older(function) || crate::sql::parser::max_positional_parameter(&function.body) > 0
}

fn is_older(function: &FunctionMeta) -> bool {
    function.definition_semantics_version < DECLARED_COLUMN_LISTS_VERSION
}

/// `context` extended by the definition `label`, or `None` when that one is
/// being checked already.
fn checking(context: &BindingContext, label: String) -> Option<BindingContext> {
    if context.older_definitions.contains(&label) {
        return None;
    }
    let mut checking = context.clone();
    checking.older_definitions.push(label);
    Some(checking)
}

fn check_query(
    query: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match bind_stored(query, catalog, context) {
        Err(error) if is_older_definition_refusal(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Refuses a function body in whose subqueries a name reads another column now.
fn check_body(
    body: &Expr,
    catalog: &Catalog,
    context: &BindingContext,
    argument: bool,
) -> Result<(), CassieError> {
    let mut body = body.clone();
    match super::outer_refs::qualify_function_body(&mut body, catalog, context, argument) {
        Err(error) if is_older_definition_refusal(&error) => Err(error),
        _ => Ok(()),
    }
}

fn check_subqueries(
    queries: &[&ParsedStatement],
    catalog: &Catalog,
    context: &BindingContext,
    outer_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    for query in queries {
        let QueryStatement::Select(select) = &query.statement else {
            continue;
        };
        let bound = super::select::bind_select_with_lateral_fields(
            select.as_ref().clone(),
            catalog,
            &CteScope::default(),
            outer_fields,
            context,
        );
        match bound {
            Err(error) if is_older_definition_refusal(&error) => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

fn user_function(
    call: &FunctionCall,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<FunctionMeta> {
    let functions = catalog.list_functions();
    // Without such a function there is nothing that a call could refuse.
    if !functions.iter().any(may_be_refused) {
        return None;
    }
    crate::catalog::function_resolution::functions_for_scope(
        &functions,
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    )
    .remove(&call.name.to_ascii_lowercase())
    .filter(|function| function.args.len() == call.args.len())
}

/// The subqueries of `expr` and the function calls outside them.
fn collect<'a>(
    expr: &'a Expr,
    queries: &mut Vec<&'a ParsedStatement>,
    calls: &mut Vec<&'a FunctionCall>,
) {
    if let Some(query) = expr.subquery_statement() {
        queries.push(query);
    }
    if let Expr::Function(function) = expr {
        calls.push(function);
    }
    let _ = expr.try_visit_children(|child| {
        collect(child, queries, calls);
        Ok::<(), std::convert::Infallible>(())
    });
}

/// [`collect`] over the expressions that a data change writes beside its source.
fn collect_written<'a>(
    statement: &'a QueryStatement,
    queries: &mut Vec<&'a ParsedStatement>,
    calls: &mut Vec<&'a FunctionCall>,
) {
    let mut expressions: Vec<&'a Expr> = Vec::new();
    let returning: &'a [SelectItem] = match statement {
        QueryStatement::Insert(insert) => {
            if let InsertSource::Values(rows) = &insert.source {
                expressions.extend(rows.iter().flatten());
            }
            if let Some(InsertConflictAction::DoUpdate {
                assignments,
                filter,
                ..
            }) = insert.on_conflict.as_ref().map(|clause| &clause.action)
            {
                expressions.extend(assignments.iter().map(|(_, value)| value));
                expressions.extend(filter.as_ref());
            }
            &insert.returning
        }
        QueryStatement::Update(update) => {
            expressions.extend(update.assignments.iter().map(|(_, value)| value));
            expressions.extend(update.filter.as_ref());
            queries.extend(update.row_subqueries.iter().map(|row| row.query.as_ref()));
            &update.returning
        }
        QueryStatement::Delete(delete) => {
            expressions.extend(delete.filter.as_ref());
            &delete.returning
        }
        _ => return,
    };
    for item in returning {
        match item {
            SelectItem::Expr { expr, .. } => expressions.push(expr),
            SelectItem::Function { function, .. } => expressions.extend(function.expressions()),
            _ => {}
        }
    }
    for expression in expressions {
        collect(expression, queries, calls);
    }
}
