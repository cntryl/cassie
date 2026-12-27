//! Data-modifying `WITH` bodies (`INSERT|UPDATE|DELETE|MERGE ... RETURNING`).
//!
//! A data-modifying CTE exposes its `RETURNING` list as its columns, so its
//! names and types are those of `SELECT <returning> FROM <target>`. The
//! statement that owns the `WITH` list keeps the bound definitions that the
//! executor runs exactly once: the data-modifying bodies, and the queries that
//! copies would run more than once.
use std::borrow::Cow;

use super::{
    bind_delete, bind_insert, bind_update, BindingContext, Catalog, CommonTableExpression,
    CteQuery, ParsedStatement, QuerySource, QueryStatement, SelectStatement,
};
use crate::sql::ast::{
    CteMaterialization, DeleteStatement, Expr, IdentifierPath, InsertConflictAction,
    InsertStatement, MergeAction, MergeStatement, MutationSource, RowSubqueryAssignment,
    SelectItem, UpdateStatement,
};
use cassie_runtime::CassieError;

pub(super) fn bind_simple_body(
    mut statement: ParsedStatement,
    catalog: &Catalog,
    scope: &super::CteScope<'_>,
    enclosing: &super::HashSet<String>,
    context: &BindingContext,
) -> Result<ParsedStatement, CassieError> {
    match statement.statement {
        QueryStatement::Select(select) if !enclosing.is_empty() => {
            let bound = super::select::bind_select_with_lateral_fields(
                *select, catalog, scope, enclosing, context,
            )?;
            statement.statement = QueryStatement::Select(Box::new(bound));
            Ok(statement)
        }
        _ => super::bind_statement(statement, catalog, scope, context),
    }
}

/// The query whose output a CTE body exposes: the body itself, or the
/// `RETURNING` view of a data-modifying body.
pub(crate) fn select_view(statement: &ParsedStatement) -> Option<Cow<'_, SelectStatement>> {
    let (table, alias, returning, joined) = match &statement.statement {
        QueryStatement::Select(select) => return Some(Cow::Borrowed(select)),
        QueryStatement::Insert(insert) => (
            &insert.table,
            insert.alias.as_deref(),
            &insert.returning,
            None,
        ),
        QueryStatement::Update(update) => (
            &update.table,
            update.alias.as_deref(),
            &update.returning,
            update.from.as_ref().map(|from| (from, &update.ctes)),
        ),
        QueryStatement::Delete(delete) => (
            &delete.table,
            delete.alias.as_deref(),
            &delete.returning,
            delete.using.as_ref().map(|using| (using, &delete.ctes)),
        ),
        QueryStatement::Merge(merge) => (
            &merge.table,
            merge.alias.as_deref(),
            &merge.returning,
            Some((&merge.source, &merge.ctes)),
        ),
        _ => return None,
    };
    if returning.is_empty() {
        return None;
    }
    let ctes = joined.map_or_else(Vec::new, |(source, listed)| {
        source_ctes(table, source, listed)
    });
    let target = QuerySource::Collection(table.clone());
    let target = match alias {
        Some(alias) => QuerySource::Aliased {
            source: Box::new(target),
            alias: alias.to_string(),
            column_aliases: Vec::new(),
        },
        None => target,
    };
    let source = match joined {
        Some((joined, _)) => {
            let joined = joined.source.clone();
            // `RETURNING *` of `MERGE` lists the source before the target.
            let (left, right) = if matches!(statement.statement, QueryStatement::Merge(_)) {
                (joined, target)
            } else {
                (target, joined)
            };
            QuerySource::Join {
                left: Box::new(left),
                right: Box::new(right),
                kind: crate::sql::ast::JoinKind::Cross,
                on: crate::sql::ast::Expr::BoolLiteral(true),
                using: Box::default(),
            }
        }
        None => target,
    };
    Some(Cow::Owned(SelectStatement {
        source,
        recursive: ctes
            .iter()
            .any(|cte| matches!(cte.query, CteQuery::Recursive { .. })),
        ctes,
        distinct: false,
        distinct_on: Vec::new(),
        projection: returning.iter().map(view_item).collect(),
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    }))
}

/// The `WITH` queries that the joined source of a data-modifying body reads:
/// those of the bound source, or before binding those of its statement. The
/// target is always a table.
fn source_ctes(
    target: &IdentifierPath,
    source: &MutationSource,
    listed: &[CommonTableExpression],
) -> Vec<CommonTableExpression> {
    let target = crate::sql::cte_identity::reference_name(target);
    source
        .query
        .as_deref()
        .map_or(listed, |query| query.ctes.as_slice())
        .iter()
        .filter(|cte| !cte_is_modifying(cte) && Some(cte.name.as_str()) != target)
        .cloned()
        .collect()
}

/// `merge_action()` is a row-image column of the mutation, typed TEXT.
fn view_item(item: &SelectItem) -> SelectItem {
    match item {
        SelectItem::Function { function, alias }
            if function.name.eq_ignore_ascii_case("merge_action") =>
        {
            SelectItem::Expr {
                expr: crate::sql::ast::Expr::Cast {
                    expr: Box::new(crate::sql::ast::Expr::StringLiteral(String::new())),
                    data_type: crate::types::DataType::Text,
                    source_type: None,
                    identity: crate::sql::ast::CastIdentity::Scalar,
                },
                alias: alias.clone().or_else(|| Some("merge_action".into())),
            }
        }
        other => other.clone(),
    }
}

/// Returns whether `statement` modifies data.
pub(crate) fn is_modifying(statement: &ParsedStatement) -> bool {
    matches!(
        statement.statement,
        QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_)
    )
}

/// Returns whether `cte` is a data-modifying CTE.
pub(crate) fn cte_is_modifying(cte: &CommonTableExpression) -> bool {
    matches!(&cte.query, CteQuery::Simple(statement) if is_modifying(statement))
}

/// Marks whether the executor runs `cte`, a query of a write's list, once.
pub(super) fn mark_run_once(cte: &mut CommonTableExpression, run_once: bool) {
    if run_once {
        cte.materialization = CteMaterialization::Materialized;
    } else if cte.materialization == CteMaterialization::Materialized {
        cte.materialization = CteMaterialization::Default;
    }
}

/// Whether the executor runs `cte` once and gives every reader its rows.
pub(crate) fn cte_runs_once(cte: &CommonTableExpression) -> bool {
    cte_is_modifying(cte)
        || (!cte.inherited && cte.materialization == CteMaterialization::Materialized)
}

/// Binds the definitions a write keeps; its other `WITH` queries are already
/// carried by the queries that read them.
fn bind_owned(
    ctes: Vec<CommonTableExpression>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Vec<CommonTableExpression>, CassieError> {
    let runs_a_query = ctes
        .iter()
        .any(|cte| cte_runs_once(cte) && !cte_is_modifying(cte));
    if runs_a_query {
        return bind_listed(ctes, catalog, context);
    }
    let mut bound = Vec::new();
    for cte in ctes {
        if cte_is_modifying(&cte) {
            bound.push(bind_body(cte, catalog, context)?);
        }
    }
    Ok(bound)
}

fn bind_body(
    mut cte: CommonTableExpression,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<CommonTableExpression, CassieError> {
    if let CteQuery::Simple(statement) = cte.query {
        let statement =
            super::bind_statement(*statement, catalog, &super::CteScope::default(), context)?;
        cte.query = CteQuery::Simple(Box::new(statement));
    }
    Ok(cte)
}

/// Binds the list up to the last definition that runs once, each in the scope of
/// those before it: a query that the executor runs may read any of them.
fn bind_listed(
    mut ctes: Vec<CommonTableExpression>,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Vec<CommonTableExpression>, CassieError> {
    let end = ctes
        .iter()
        .rposition(cte_runs_once)
        .map_or(0, |last| last + 1);
    ctes.truncate(end);
    let recursive = ctes
        .iter()
        .any(|cte| matches!(cte.query, CteQuery::Recursive { .. }));
    let mut scope = super::CteScope::default();
    let mut bound = Vec::with_capacity(ctes.len());
    for cte in ctes {
        // Nothing can read a write without a `RETURNING` list.
        let unreadable = matches!(
            &cte.query,
            CteQuery::Simple(statement) if select_view(statement).is_none()
        );
        if unreadable {
            bound.push(bind_body(cte, catalog, context)?);
            continue;
        }
        bound.extend(super::select::bind_declarations(
            vec![cte],
            recursive,
            catalog,
            &mut scope,
            &super::HashSet::new(),
            context,
        )?);
    }
    Ok(bound)
}

pub(super) fn insert(
    statement: InsertStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<InsertStatement, CassieError> {
    // A joined source binds against the inherited definitions too.
    let ctes = statement.ctes.clone();
    let mut bound = bind_insert(statement, catalog, context)?;
    if let Some(conflict) = &bound.on_conflict {
        if let InsertConflictAction::DoUpdate { assignments, .. } = &conflict.action {
            validate_identity_updates(
                catalog,
                &bound.table,
                assignments,
                &conflict.update_row_subqueries,
            )?;
        }
    }
    bound.ctes = bind_owned(ctes, catalog, context)?;
    Ok(bound)
}

pub(super) fn update(
    statement: UpdateStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<UpdateStatement, CassieError> {
    // A joined source binds against the inherited definitions too.
    let ctes = statement.ctes.clone();
    let mut bound = bind_update(statement, catalog, context)?;
    validate_identity_updates(
        catalog,
        &bound.table,
        &bound.assignments,
        &bound.row_subqueries,
    )?;
    bound.ctes = bind_owned(ctes, catalog, context)?;
    Ok(bound)
}

pub(super) fn delete(
    statement: DeleteStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<DeleteStatement, CassieError> {
    // A joined source binds against the inherited definitions too.
    let ctes = statement.ctes.clone();
    let mut bound = bind_delete(statement, catalog, context)?;
    bound.ctes = bind_owned(ctes, catalog, context)?;
    Ok(bound)
}

pub(super) fn merge(
    statement: MergeStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<MergeStatement, CassieError> {
    // A joined source binds against the inherited definitions too.
    let ctes = statement.ctes.clone();
    let mut bound = super::commands::bind_merge(statement, catalog, context)?;
    for clause in &bound.clauses {
        if let MergeAction::Update {
            assignments,
            row_subqueries,
        } = &clause.action
        {
            validate_identity_updates(catalog, &bound.table, assignments, row_subqueries)?;
        }
    }
    bound.ctes = bind_owned(ctes, catalog, context)?;
    refuse_written_target(&bound)?;
    Ok(bound)
}

/// Check resolved target names before evaluating any rows or consuming sequence
/// values. A row subquery supplies an explicit value for every target column.
fn validate_identity_updates(
    catalog: &Catalog,
    table: &IdentifierPath,
    assignments: &[(String, Expr)],
    rows: &[RowSubqueryAssignment],
) -> Result<(), CassieError> {
    let constraints = catalog.get_constraints(table.as_ref());
    let explicit = assignments
        .iter()
        .filter(|(_, value)| !value.is_default_assignment())
        .map(|(name, _)| name)
        .chain(rows.iter().flat_map(|row| &row.columns));
    for name in explicit {
        let constraint = constraints
            .iter()
            .find(|constraint| constraint.field == *name);
        let detail = match constraint {
            Some(constraint) if constraint.generated.is_some() => {
                format!("Column \"{name}\" is a generated column.")
            }
            Some(constraint)
                if constraint.identity == Some(crate::catalog::IdentityGeneration::Always) =>
            {
                format!("Column \"{name}\" is an identity column defined as GENERATED ALWAYS.")
            }
            _ => continue,
        };
        {
            return Err(cassie_runtime::DiagnosticError::new(
                "428C9",
                format!("column \"{name}\" can only be updated to DEFAULT"),
            )
            .with_detail(detail)
            .into());
        }
    }
    Ok(())
}

/// PostgreSQL refuses to change a row that a `WITH` query of the statement has
/// changed. That is not tracked here, so `MERGE` must write another table than
/// its `WITH` queries do.
fn refuse_written_target(statement: &MergeStatement) -> Result<(), CassieError> {
    let written = statement.ctes.iter().find(|cte| {
        let CteQuery::Simple(body) = &cte.query else {
            return false;
        };
        let table = match &body.statement {
            QueryStatement::Insert(insert) => &insert.table,
            QueryStatement::Update(update) => &update.table,
            QueryStatement::Delete(delete) => &delete.table,
            QueryStatement::Merge(merge) => &merge.table,
            _ => return false,
        };
        table.as_str() == statement.table.as_str()
    });
    match written {
        Some(cte) => Err(CassieError::Unsupported(format!(
            "WITH query \"{}\" writes the table of this MERGE, which is not supported",
            cte.name
        ))),
        None => Ok(()),
    }
}
