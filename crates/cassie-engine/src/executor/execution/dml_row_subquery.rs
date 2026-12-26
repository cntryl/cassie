//! `SET (a, b) = (SELECT ...)`: evaluates a one-row subquery per target row.
//!
//! References the subquery cannot resolve against its own relations are
//! outer references to the joined mutation row; they are replaced with that
//! row's values before the subquery is bound and run. Values cannot be put into
//! a query that is inside the subquery, so a subquery with one reads the row
//! while it runs instead.

use std::collections::HashSet;

use cassie_runtime::controls::QueryExecutionControls;

use super::dml_assigned_casts::AssignedCasts;
use super::dml_joined::{ExecutionScope, JoinedTarget, SourceRows};
use super::{
    check_timeout, execute_plan, BatchRow, CteContext, Expr, QueryError, QuerySource, Value,
};
use crate::executor::batch::RowAccess;
use crate::executor::execution::dispatch::build_exists_logical_plan;
use crate::executor::execution::subquery_runs::{
    self, source_qualifiers, spells, written_qualifier, Need, Subqueries,
};
use crate::executor::execution::{
    execute_plan_with_outer_row, plan_execution_env_with_parameter_oids,
};
use crate::sql::ast::{
    CteQuery, ParsedStatement, QueryStatement, RowSubqueryAssignment, SelectItem, SelectStatement,
};
use crate::types::row_identity::is_identity_reference;
use crate::types::DataType;
use cassie_runtime::{CassieError, DiagnosticError};

#[path = "dml_row_subquery_owner.rs"]
mod owner;
pub(super) use owner::OwnedAssignmentValues;

pub(super) enum PreparedRowSubquery {
    Correlated(RowSubqueryAssignment),
    Uncorrelated {
        columns: Vec<String>,
        values: Vec<Value>,
    },
}

/// What a row subquery can name of the row being written.
pub(super) struct WrittenRow {
    /// The names of its relations, as they are spelled.
    relations: HashSet<String>,
    /// Which of `id` and `_id` are columns of one of them, and not only names
    /// of the hidden row identity.
    declared_identities: HashSet<String>,
}

impl WrittenRow {
    pub(super) fn new(target: &JoinedTarget<'_>, source: &SourceRows) -> Self {
        let relations = source.fields.iter().map(|field| field.qualifier.clone());
        let read = source.fields.iter().filter(|field| !field.hidden);
        let columns = target.schema.fields.iter().map(|field| &field.name);
        Self {
            relations: relations
                .chain(std::iter::once(target.qualifier.to_owned()))
                .collect(),
            declared_identities: columns
                .chain(read.map(|field| &field.column))
                .filter(|column| is_identity_reference(column, false))
                .map(|column| column.to_ascii_lowercase())
                .collect(),
        }
    }

    /// Refuses a name that the subquery takes from around it but that is no
    /// column of the row. The row itself finds a column by its bare name too,
    /// whatever relation is written before it.
    fn admit(&self, name: &str) -> Result<(), QueryError> {
        let Ok(column) = crate::sql::ColumnIdentifierPath::parse(name) else {
            return Ok(());
        };
        let Some(relation) = column.namespace_prefix_keys().pop() else {
            let column = column.final_name().to_ascii_lowercase();
            let hidden = is_identity_reference(&column, false)
                && !self.declared_identities.contains(&column);
            return if hidden {
                Err(CassieError::UndefinedColumn(name.to_owned()).into())
            } else {
                Ok(())
            };
        };
        if spells(&self.relations, &relation) {
            return Ok(());
        }
        let message = format!(
            "missing FROM-clause entry for table \"{}\"",
            relation.trim_matches('"')
        );
        Err(CassieError::from(DiagnosticError::new("42P01", message)).into())
    }
}

pub(super) fn prepare_row_subqueries(
    scope: &ExecutionScope<'_>,
    assignments: &[RowSubqueryAssignment],
    written: &WrittenRow,
) -> Result<Vec<PreparedRowSubquery>, QueryError> {
    assignments
        .iter()
        .map(|assignment| {
            let QueryStatement::Select(select) = &assignment.query.statement else {
                return Ok(PreparedRowSubquery::Correlated(assignment.clone()));
            };
            let inner = select_inner_qualifiers(select);
            let takes_names = takes_names_inside(scope, select, &assignment.query, written)?;
            if takes_names || select_references_outer(select, &inner, &written.relations) {
                return Ok(PreparedRowSubquery::Correlated(assignment.clone()));
            }
            let mut values = evaluate_row_subquery(scope, assignment, &BatchRow::new(Vec::new()))?;
            Ok(PreparedRowSubquery::Uncorrelated {
                columns: assignment.columns.clone(),
                values: values.take_values(),
            })
        })
        .collect()
}

/// The names the relations of `select` itself are known by, as they are spelled.
fn select_inner_qualifiers(select: &SelectStatement) -> HashSet<String> {
    let mut inner = HashSet::new();
    source_qualifiers(&select.source, &mut inner);
    for cte in &select.ctes {
        inner.insert(crate::catalog::canonical_identifier_component(&cte.name));
    }
    inner
}

fn select_references_outer(
    select: &SelectStatement,
    inner: &HashSet<String>,
    outer: &HashSet<String>,
) -> bool {
    let bare_outer = matches!(select.source, QuerySource::SingleRow);
    let references = |expr: &Expr| {
        expr.any_descendant_or_self(&mut |node| {
            let Expr::Column(name) = node else {
                return node
                    .subquery_statement()
                    .is_some_and(|statement| query_references_outer(statement, inner, outer));
            };
            let Ok(column) = crate::sql::ColumnIdentifierPath::parse(name) else {
                return false;
            };
            if column.is_qualified() {
                // Only a name spelled alike is certainly inner: the row decides
                // between names that differ in case when it is substituted.
                let qualifier = written_qualifier(&column);
                !spells(inner, &qualifier) && holds(outer, &qualifier)
            } else {
                bare_outer
            }
        })
    };
    select.projection.iter().any(|item| match item {
        SelectItem::Column { name, .. } => references(&Expr::Column(name.clone())),
        SelectItem::Expr { expr, .. } => references(expr),
        SelectItem::Function { function, .. } => function.expressions().any(references),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(function.partition_by.iter())
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(references),
        SelectItem::Wildcard => false,
    }) || select
        .filter
        .iter()
        .chain(select.having.iter())
        .chain(select.group_by.iter())
        .chain(select.distinct_on.iter())
        .chain(select.order.iter().map(|order| &order.expr))
        .any(references)
        || source_references_outer(&select.source, inner, outer)
        || select.ctes.iter().any(|cte| match &cte.query {
            CteQuery::Simple(statement) => query_references_outer(statement, inner, outer),
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                query_references_outer(base, inner, outer)
                    || query_references_outer(recursive, inner, outer)
            }
        })
        || select
            .set
            .as_ref()
            .is_some_and(|set| nested_references_outer(&set.right, inner, outer))
}

/// Whether a query inside another one names a relation of the row. It sees
/// the relations of the queries around it before those of the row.
fn nested_references_outer(
    select: &SelectStatement,
    enclosing: &HashSet<String>,
    outer: &HashSet<String>,
) -> bool {
    let mut inner = select_inner_qualifiers(select);
    inner.extend(enclosing.iter().cloned());
    select_references_outer(select, &inner, outer)
}

fn query_references_outer(
    statement: &ParsedStatement,
    enclosing: &HashSet<String>,
    outer: &HashSet<String>,
) -> bool {
    matches!(&statement.statement, QueryStatement::Select(select)
        if nested_references_outer(select, enclosing, outer))
}

fn source_references_outer(
    source: &QuerySource,
    inner: &HashSet<String>,
    outer: &HashSet<String>,
) -> bool {
    match source {
        QuerySource::Subquery { select, .. } => nested_references_outer(select, inner, outer),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_references_outer(source, inner, outer)
        }
        QuerySource::Join { left, right, .. } => {
            source_references_outer(left, inner, outer)
                || source_references_outer(right, inner, outer)
        }
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

/// Whether there is a query inside `select`, which values cannot be put into.
fn has_inner_query(select: &SelectStatement) -> bool {
    select.projection.iter().any(|item| match item {
        SelectItem::Expr { expr, .. } => expr.contains_subquery(),
        SelectItem::Function { function, .. } => {
            function.expressions().any(Expr::contains_subquery)
        }
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(function.partition_by.iter())
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(Expr::contains_subquery),
        SelectItem::Column { .. } | SelectItem::Wildcard => false,
    }) || select
        .filter
        .iter()
        .chain(select.having.iter())
        .chain(select.group_by.iter())
        .chain(select.distinct_on.iter())
        .chain(select.order.iter().map(|order| &order.expr))
        .any(Expr::contains_subquery)
        || source_has_inner_query(&select.source)
        || !select.ctes.is_empty()
        || select.set.is_some()
}

fn source_has_inner_query(source: &QuerySource) -> bool {
    match source {
        QuerySource::Subquery { .. } => true,
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_has_inner_query(source)
        }
        QuerySource::Join {
            left, right, on, ..
        } => {
            on.contains_subquery() || source_has_inner_query(left) || source_has_inner_query(right)
        }
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

/// Whether a subquery with a query inside it names a column of the row, also
/// one without its table, which only the sources of the queries tell.
fn takes_names_inside(
    scope: &ExecutionScope<'_>,
    select: &SelectStatement,
    statement: &ParsedStatement,
    written: &WrittenRow,
) -> Result<bool, QueryError> {
    if !has_inner_query(select) {
        return Ok(false);
    }
    let (_read, _overlay) =
        crate::executor::execution::entrypoints::enter_statement_read(scope.controls);
    let ctes = CteContext::new();
    let context = resolution_context(scope, &ctes, scope.controls);
    let outer = subquery_runs::seen_outer_names(&context, statement)?;
    outer
        .names
        .iter()
        .try_for_each(|name| written.admit(name))?;
    Ok(outer.clear && !outer.names.is_empty())
}

fn resolution_context<'a>(
    scope: &ExecutionScope<'a>,
    ctes: &'a CteContext,
    controls: &'a QueryExecutionControls,
) -> super::ExistsResolutionContext<'a> {
    super::ExistsResolutionContext {
        cassie: scope.cassie,
        session: scope.session,
        binding_context: None,
        cte_context: ctes,
        user_functions: scope.user_functions,
        params: scope.params,
        parameter_type_oids: &[],
        controls,
        outer_row: None,
        subqueries: None,
    }
}

/// Whether `qualifiers` has `qualifier` in any case.
fn holds(qualifiers: &HashSet<String>, qualifier: &str) -> bool {
    let bare = qualifier.trim_matches('"');
    qualifiers
        .iter()
        .any(|name| name.trim_matches('"').eq_ignore_ascii_case(bare))
}

/// The statements that are run for each target row.
pub(super) fn statements(
    prepared: &[PreparedRowSubquery],
) -> impl Iterator<Item = &ParsedStatement> {
    prepared.iter().filter_map(|prepared| match prepared {
        PreparedRowSubquery::Correlated(assignment) => Some(&*assignment.query),
        PreparedRowSubquery::Uncorrelated { .. } => None,
    })
}

pub(super) fn evaluate_prepared_row_subquery(
    scope: &ExecutionScope<'_>,
    subqueries: &Subqueries<'_>,
    prepared: &PreparedRowSubquery,
    outer: &BatchRow,
) -> Result<Vec<Value>, QueryError> {
    match prepared {
        PreparedRowSubquery::Correlated(assignment) => {
            let known = known_values(scope, subqueries, assignment, outer)?;
            if let Some(values) = known {
                return Ok(values);
            }
            evaluate_row_subquery(scope, assignment, outer).map(|mut values| values.take_values())
        }
        PreparedRowSubquery::Uncorrelated { values, .. } => Ok(values.clone()),
    }
}

/// The values for `outer` when the subquery need not be planned for it.
fn known_values(
    scope: &ExecutionScope<'_>,
    subqueries: &Subqueries<'_>,
    assignment: &RowSubqueryAssignment,
    outer: &BatchRow,
) -> Result<Option<Vec<Value>>, QueryError> {
    let (_read, _overlay) =
        crate::executor::execution::entrypoints::enter_statement_read(scope.controls);
    let ctes = CteContext::new();
    let context = super::ExistsResolutionContext {
        outer_row: Some(outer),
        subqueries: Some(subqueries),
        ..resolution_context(scope, &ctes, scope.controls)
    };
    let width = assignment.columns.len();
    let Some(known) = subquery_runs::rows(&context, &assignment.query, Need::Columns(width))?
    else {
        return Ok(None);
    };
    match known.rows.as_slice() {
        [] => Ok(Some(vec![Value::Null; width])),
        [values] => {
            let mut values = values.clone();
            convert(scope, assignment, &mut values)?;
            Ok(Some(values))
        }
        _ => Err(owner::more_than_one_row()),
    }
}

/// The values one row subquery assigns to its columns.
pub(super) fn evaluate_row_subquery(
    scope: &ExecutionScope<'_>,
    assignment: &RowSubqueryAssignment,
    outer: &BatchRow,
) -> Result<OwnedAssignmentValues, QueryError> {
    check_timeout(scope.controls)?;
    if let QueryStatement::Select(select) = &assignment.query.statement {
        if !outer.entries().is_empty() && has_inner_query(select) {
            return evaluate_beside_the_row(scope, assignment, outer);
        }
    }
    let mut statement = (*assignment.query).clone();
    let mut params = scope.params.to_vec();
    if let QueryStatement::Select(select) = &mut statement.statement {
        substitute_select(select, outer, &mut params);
    }
    let plan = crate::executor::execution::dispatch::build_logical_plan_in_session(
        scope.cassie,
        scope.session,
        &statement,
    )?;
    let controls = crate::executor::execution::entrypoints::statement_read_controls(
        scope.cassie,
        scope.session,
        scope.controls,
    )?;
    let (_read_scope, _overlay_scope) =
        crate::executor::execution::entrypoints::enter_statement_read(&controls);
    let mut cte_context = CteContext::new();
    let rows = execute_plan(
        scope.cassie,
        scope.session,
        &plan,
        &mut cte_context,
        scope.user_functions,
        &params,
        &controls,
    )?;
    let mut values = owner::retain_rows(rows, assignment.columns.len(), &controls)?;
    convert(scope, assignment, values.values_mut())?;
    Ok(values)
}

/// Converts the values of one row to the types of their columns.
fn convert(
    scope: &ExecutionScope<'_>,
    assignment: &RowSubqueryAssignment,
    values: &mut [Value],
) -> Result<(), QueryError> {
    AssignedCasts::new(
        &assignment.casts,
        scope.user_functions,
        scope.session,
        scope.controls,
    )
    .map_or(Ok(()), |casts| casts.assigned(values))
}

/// Runs a subquery that reads the row while it runs, as the queries of
/// `SET column = (SELECT ...)` do.
fn evaluate_beside_the_row(
    scope: &ExecutionScope<'_>,
    assignment: &RowSubqueryAssignment,
    outer: &BatchRow,
) -> Result<OwnedAssignmentValues, QueryError> {
    let controls = crate::executor::execution::entrypoints::statement_read_controls(
        scope.cassie,
        scope.session,
        scope.controls,
    )?
    .for_uncapped_input();
    let (_read_scope, _overlay_scope) =
        crate::executor::execution::entrypoints::enter_statement_read(&controls);
    let ctes = CteContext::new();
    let context = super::ExistsResolutionContext {
        outer_row: Some(outer),
        ..resolution_context(scope, &ctes, &controls)
    };
    let plan = build_exists_logical_plan(&context, &assignment.query)?;
    let (plan, _bound_memory) = if crate::sql::pagination::plan_needs_resolution(&plan, &controls)?
    {
        let (resolved, reservation) =
            crate::sql::pagination::resolve_plan(&plan, scope.params, &controls)?;
        (resolved, Some(reservation))
    } else {
        (plan, None)
    };
    let row = crate::executor::execution::exists_correlated::scoped_outer_row(
        &context,
        &plan.source,
        outer,
    )?;
    let env = plan_execution_env_with_parameter_oids(
        scope.cassie,
        scope.session,
        scope.user_functions,
        scope.params,
        &[],
        &controls,
    );
    let mut cte_context = CteContext::new();
    let rows = execute_plan_with_outer_row(&env, &plan, &mut cte_context, Some(&row))?;
    owner::retain_rows(rows, assignment.columns.len(), &controls)
}

fn substitute_select(select: &mut SelectStatement, outer: &BatchRow, params: &mut Vec<Value>) {
    let inner = select_inner_qualifiers(select);
    let bare_outer = matches!(select.source, QuerySource::SingleRow);
    let context = Substitution {
        outer,
        inner: &inner,
        bare_outer,
    };
    for item in &mut select.projection {
        match item {
            SelectItem::Column { name, alias } => {
                let expr = context.substitute(&Expr::Column(name.clone()), params);
                if !matches!(expr, Expr::Column(_)) {
                    let alias = alias.take().or_else(|| Some(output_label(name)));
                    *item = SelectItem::Expr { expr, alias };
                }
            }
            SelectItem::Expr { expr, .. } => *expr = context.substitute(expr, params),
            SelectItem::Function { function, .. } => {
                for argument in function.expressions_mut() {
                    *argument = context.substitute(argument, params);
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expression in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    *expression = context.substitute(expression, params);
                }
            }
            SelectItem::Wildcard => {}
        }
    }
    for expr in select
        .filter
        .iter_mut()
        .chain(select.having.iter_mut())
        .chain(select.group_by.iter_mut())
        .chain(select.distinct_on.iter_mut())
        .chain(select.order.iter_mut().map(|order| &mut order.expr))
    {
        *expr = context.substitute(expr, params);
    }
    substitute_source(&mut select.source, &context, params);
}

fn output_label(name: &str) -> String {
    crate::sql::ColumnIdentifierPath::parse(name).map_or_else(
        |_| name.to_string(),
        |column| column.implicit_output_label(),
    )
}

fn substitute_source(
    source: &mut QuerySource,
    context: &Substitution<'_>,
    params: &mut Vec<Value>,
) {
    match source {
        QuerySource::Join {
            left, right, on, ..
        } => {
            *on = context.substitute(on, params);
            substitute_source(left, context, params);
            substitute_source(right, context, params);
        }
        QuerySource::Aliased { source, .. } => substitute_source(source, context, params),
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            substitute_source(source, context, params);
            *rate = context.substitute(rate, params);
            if let Some(seed) = repeatable {
                *seed = context.substitute(seed, params);
            }
        }
        QuerySource::Values { rows } => {
            for value in rows.iter_mut().flatten() {
                *value = context.substitute(value, params);
            }
        }
        QuerySource::Subquery { select, .. } => substitute_select(select, context.outer, params),
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::SingleRow => {}
    }
}

struct Substitution<'a> {
    outer: &'a BatchRow,
    inner: &'a HashSet<String>,
    bare_outer: bool,
}

impl Substitution<'_> {
    fn substitute(&self, expr: &Expr, params: &mut Vec<Value>) -> Expr {
        match expr {
            Expr::Column(name) => {
                let Some(value) = self.outer_value(name) else {
                    return expr.clone();
                };
                let input = literal(value, params);
                // The subquery is rebound without the fresh parameter's OID.
                // Carry the declared type, including for a SQL NULL, without
                // converting the array or changing its bounds.
                match self.outer.column_type(name) {
                    Some(data_type)
                        if matches!(
                            data_type.flattened(),
                            DataType::Array(_) | DataType::Enum(_)
                        ) =>
                    {
                        Expr::Cast {
                            expr: Box::new(input),
                            data_type: data_type.clone(),
                            source_type: Some(data_type.clone()),
                            identity: crate::sql::ast::CastIdentity::Carried,
                        }
                    }
                    _ => input,
                }
            }
            Expr::Exists(_) => expr.clone(),
            _ => expr.map_children(|child| self.substitute(child, params)),
        }
    }

    fn outer_value(&self, name: &str) -> Option<Value> {
        let column = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
        if column.is_qualified() {
            // A relation spelled alike decides before one that differs only in
            // case, inside the subquery first.
            let qualifier = written_qualifier(&column);
            if spells(self.inner, &qualifier)
                || (holds(self.inner, &qualifier) && !self.outer_spells(&qualifier))
            {
                return None;
            }
        } else if !self.bare_outer {
            return None;
        }
        self.outer.get(name).cloned()
    }

    fn outer_spells(&self, qualifier: &str) -> bool {
        let bare = qualifier.trim_matches('"');
        self.outer.entries().iter().any(|(entry, _)| {
            entry
                .rsplit_once('.')
                .is_some_and(|(written, _)| written.trim_matches('"') == bare)
        })
    }
}

fn literal(value: Value, params: &mut Vec<Value>) -> Expr {
    match value {
        Value::Null => Expr::Null,
        Value::Int64(value) => Expr::IntegerLiteral(value),
        Value::Bool(value) => Expr::BoolLiteral(value),
        Value::String(value) => Expr::StringLiteral(value),
        value => {
            params.push(value);
            Expr::Param(params.len() - 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_preserve_cte_components_in_row_subquery_qualifiers() {
        // Arrange
        let source = QuerySource::Cte("part.one".into());
        let mut names = HashSet::new();

        // Act
        source_qualifiers(&source, &mut names);

        // Assert
        assert!(names.contains("\"part.one\""));
        assert!(!names.contains("part.one"));
    }

    #[test]
    fn should_substitute_outer_reference_in_window_filter() {
        // Arrange
        let parsed =
            crate::sql::parse_statement("SELECT SUM(1) FILTER (WHERE target.id = 1) OVER ()")
                .expect("window aggregate query");
        let QueryStatement::Select(mut select) = parsed.statement else {
            panic!("SELECT statement");
        };
        let outer = BatchRow::new(vec![("target.id".into(), Value::Int64(1))]);
        let mut params = Vec::new();

        // Act
        substitute_select(&mut select, &outer, &mut params);

        // Assert
        let SelectItem::WindowFunction { function, .. } = &select.projection[0] else {
            panic!("window projection");
        };
        let filter = function.filter.as_deref().expect("window filter");
        assert!(!filter.any_descendant_or_self(&mut |expr| matches!(expr, Expr::Column(_))));
    }
}
