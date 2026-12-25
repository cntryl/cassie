//! Correlated `EXISTS` in a `WHERE` filter.
//!
//! A subquery that references the enclosing row cannot be folded to one
//! boolean up front. Each candidate row is instead offered to the subquery as
//! its outer row (the same mechanism a `LATERAL` source uses): the binder sees
//! the row's columns as extra known fields and the executor merges the row
//! into every subquery source row, so `orders.uid = users.uid` compares the
//! inner column with this outer row's value.

use super::{
    batch, filter, Batch, BatchRow, ExistsResolutionContext, Expr, QueryError, QuerySource,
};
use crate::types::ColumnName;

/// Returns whether `expr` contains an `EXISTS` or other subquery.
pub(super) fn contains_exists(expr: &Expr) -> bool {
    expr.contains_subquery()
}

pub(super) fn contains_exists_or_routine_subquery(
    expr: &Expr,
    user_functions: &std::collections::HashMap<String, crate::catalog::FunctionMeta>,
) -> bool {
    contains_exists(expr) || filter::expression_contains_routine_subquery(expr, user_functions)
}

/// Keeps the rows of `batches` for which `filter_expr` holds, evaluating each
/// `EXISTS` with that row as the subquery's outer row.
///
/// # Errors
///
/// Returns an error when a subquery fails to bind or execute.
pub(super) fn filter_rows_per_outer_row(
    context: &ExistsResolutionContext<'_>,
    source: &QuerySource,
    filter_expr: &Expr,
    batches: Vec<Batch>,
    search_context: Option<&filter::SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
    let subqueries = super::subquery_runs::Subqueries::of(source, [filter_expr]);
    let qualifier = outer_qualifier(source);
    let mut terms = Vec::new();
    crate::planner::lateral_filter::conjuncts(filter_expr, &mut terms);
    // A prefilter also runs in the complete predicate on retained rows.
    // A volatile call can be evaluated only in the complete predicate.
    terms.retain(|term| {
        !contains_exists_or_routine_subquery(term, context.user_functions)
            && !super::volatile_plan_inspection::expression_evaluates_volatile(
                term,
                &context.cassie.catalog,
            )
    });
    let mut kept = Vec::new();
    let mut names = OuterNames::default();
    for row in batch::flatten_batches(batches) {
        super::check_timeout(context.controls)?;
        if rejected_without_subquery(context, &terms, &row, search_context) {
            continue;
        }
        let outer = qualified_outer_row(context, source, &row, qualifier.as_deref(), &mut names)?;
        let row_context = ExistsResolutionContext {
            outer_row: Some(&outer),
            subqueries: Some(&subqueries),
            ..*context
        };
        let resolve = |expr: &Expr,
                       local_args: Option<
            &std::collections::HashMap<String, crate::types::Value>,
        >| {
            super::resolve_exists_expr_with_local_args(&row_context, expr, local_args)
        };
        let value = filter::evaluate_resolving_exists(
            &row,
            filter_expr,
            filter::ExistsValueContext {
                params: context.params,
                search: search_context,
                functions: context.user_functions,
                session: context.session,
                resolver: &resolve,
            },
        )
        .map_err(|error| {
            if let QueryError::Cassie(error @ cassie_runtime::CassieError::UndefinedColumn(_)) =
                error
            {
                QueryError::Cassie(cassie_runtime::CassieError::Execution(error.to_string()))
            } else {
                error
            }
        })?;
        match value {
            crate::types::Value::Bool(true) => kept.push(row),
            crate::types::Value::Bool(false) | crate::types::Value::Null => {}
            _ => {
                return Err(QueryError::General(
                    "Boolean expression requires BOOLEAN or SQL NULL".into(),
                ));
            }
        }
    }
    Ok(batch::chunk_rows(kept, batch::DEFAULT_BATCH_SIZE))
}

/// Whether a subquery-free conjunct of the filter is already false or NULL for `row`, so the
/// row is removed without running its subqueries (PostgreSQL evaluates such quals first). A
/// conjunct that cannot be evaluated here decides nothing.
fn rejected_without_subquery(
    context: &ExistsResolutionContext<'_>,
    terms: &[&Expr],
    row: &BatchRow,
    search_context: Option<&filter::SearchContext>,
) -> bool {
    terms.iter().any(|term| {
        matches!(
            filter::evaluate_expr_value(
                row,
                term,
                context.params,
                search_context,
                context.user_functions,
                context.session,
                None,
            ),
            Ok(crate::types::Value::Bool(false) | crate::types::Value::Null)
        )
    })
}

/// The name the enclosing relation's columns are qualified with, for a
/// single-relation source whose rows carry unqualified column names.
pub(super) fn outer_qualifier(source: &QuerySource) -> Option<String> {
    match source {
        QuerySource::Collection(name) => {
            Some(crate::catalog::local_name(name).to_ascii_lowercase())
        }
        QuerySource::Subquery { alias, .. } => Some(alias.to_ascii_lowercase()),
        QuerySource::Cte(name) => Some(crate::sql::cte_identity::folded_qualifier(name)),
        QuerySource::TableFunction { name, .. } => Some(name.to_ascii_lowercase()),
        QuerySource::Aliased { alias, .. } => Some(cassie_binder::aliases::qualifier(alias)),
        _ => None,
    }
}

/// Explicit VALUES labels refer to the source's emitted column ordinals.
pub(super) fn named_values_columns(source: &QuerySource) -> Option<(&str, &[String])> {
    match source {
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } if matches!(source.as_ref(), QuerySource::Values { .. })
            && !column_aliases.is_empty() =>
        {
            Some((alias, column_aliases))
        }
        _ => None,
    }
}

/// Renames every unqualified entry to `qualifier.column`, so an unqualified
/// name inside the subquery resolves to the subquery's own columns first
/// (PostgreSQL scoping) and reaches the outer row only through its suffix.
fn qualified_outer_row(
    context: &ExistsResolutionContext<'_>,
    source: &QuerySource,
    row: &BatchRow,
    qualifier: Option<&str>,
    names: &mut OuterNames,
) -> Result<BatchRow, QueryError> {
    if row.has_outer_scope()
        || matches!(source, QuerySource::Join { .. })
        || named_values_columns(source).is_some()
    {
        let env = super::source::SourceExecutionEnv {
            cassie: context.cassie,
            session: context.session,
            binding_context: context.binding_context,
            user_functions: context.user_functions,
            params: context.params,
            parameter_type_oids: context.parameter_type_oids,
            controls: context.controls,
            columns: None,
        };
        return super::exists_projection::outer_row(&env, source, row);
    }
    let Some(qualifier) = qualifier else {
        return Ok(row.clone());
    };
    Ok(BatchRow::new(
        row.entries()
            .iter()
            .enumerate()
            .map(|(position, (name, value))| {
                let outer = names.get(position, name, || {
                    super::outer_names::outer_field_name(
                        &context.cassie.catalog,
                        source,
                        Some(qualifier),
                        name,
                    )
                    .into()
                });
                (outer, value.clone())
            })
            .collect(),
    ))
}

/// The outer names of the columns by their position in the last row. The rows
/// of a source seldom differ in them.
#[derive(Default)]
struct OuterNames(Vec<(ColumnName, ColumnName)>);

impl OuterNames {
    fn get(
        &mut self,
        position: usize,
        name: &ColumnName,
        outer: impl FnOnce() -> ColumnName,
    ) -> ColumnName {
        if let Some((known, outer)) = self.0.get(position) {
            if known == name {
                return outer.clone();
            }
        }
        let outer = outer();
        self.0.truncate(position);
        self.0.push((name.clone(), outer.clone()));
        outer
    }
}

/// Returns the qualified outer row with unqualified aliases for the columns
/// the subquery's own relations do not define, so an unqualified name
/// resolves to the innermost scope first, as in PostgreSQL.
pub(super) fn scoped_outer_row(
    context: &ExistsResolutionContext<'_>,
    source: &QuerySource,
    row: &BatchRow,
) -> Result<BatchRow, QueryError> {
    use cassie_runtime::memory::retained::{add, lookup_bytes, mul, value_clone_bytes};
    use std::mem::size_of;
    super::check_timeout(context.controls)?;
    let mut inner_columns = cassie_runtime::accounted::AccountedVec::try_new(context.controls)?;
    collect_source_columns(context, source, &mut inner_columns)?;
    let mut names = 0_usize;
    let mut bytes = mul(
        row.entries().len(),
        size_of::<(crate::types::ColumnName, crate::types::Value)>() + size_of::<(String, usize)>(),
    )?;
    for (name, value) in row.entries() {
        super::check_timeout(context.controls)?;
        // Canonical field spelling may quote/escape the stored final component.
        let alias = add(mul(name.len(), 2)?, 2)?;
        names = add(names, add(name.len(), alias)?)?;
        bytes = add(
            bytes,
            add(add(name.len(), alias)?, value_clone_bytes(value)?)?,
        )?;
    }
    for (name, _) in row.aliases() {
        super::check_timeout(context.controls)?;
        names = add(names, name.len())?;
        bytes = add(bytes, add(size_of::<(String, usize)>(), name.len())?)?;
    }
    let alias_count = add(row.entries().len(), row.aliases().len())?;
    bytes = add(
        bytes,
        lookup_bytes(add(row.entries().len(), alias_count)?, names)?,
    )?;
    bytes = add(
        bytes,
        size_of::<cassie_runtime::controls::QueryMemoryReservation>() + 2 * size_of::<usize>(),
    )?;
    let memory = std::sync::Arc::new(context.controls.reserve_query_memory(bytes)?);
    let mut aliases = Vec::new();
    aliases
        .try_reserve_exact(alias_count)
        .map_err(|error| cassie_runtime::CassieError::ResourceLimit(error.to_string()))?;
    // An explicit SQL label owns its bare name before inferred row suffixes.
    for (name, index) in row.aliases() {
        super::check_timeout(context.controls)?;
        let qualified =
            crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|path| path.is_qualified());
        let column = crate::sql::ColumnIdentifierPath::stored_row_field_key(name);
        if qualified || !inner_columns.as_slice().contains(&column) {
            aliases.push((name.clone(), *index));
        }
    }
    for (index, (name, _)) in row.entries().iter().enumerate() {
        super::check_timeout(context.controls)?;
        let column = crate::sql::ColumnIdentifierPath::stored_row_field_key(name);
        if !inner_columns.as_slice().contains(&column) {
            aliases.push((column.into(), index));
        }
    }
    let mut retained = BatchRow::with_aliases(row.entries().to_vec(), aliases)
        .with_optional_data_types(row.shared_data_types())
        .with_query_memory(row.query_memory())
        .with_operator_memory(row.operator_memory());
    if let Some(ancestor) = row.outer_scope() {
        retained = retained.with_outer_scope(std::sync::Arc::clone(ancestor));
    }
    retained.attach_operator_memory(context.controls, memory)?;
    Ok(retained)
}

fn collect_source_columns(
    context: &ExistsResolutionContext<'_>,
    source: &QuerySource,
    columns: &mut cassie_runtime::accounted::AccountedVec<String>,
) -> Result<(), QueryError> {
    fn append<'a>(
        context: &ExistsResolutionContext<'_>,
        names: impl Iterator<Item = &'a str>,
        columns: &mut cassie_runtime::accounted::AccountedVec<String>,
    ) -> Result<(), QueryError> {
        for name in names {
            super::check_timeout(context.controls)?;
            let bytes = name
                .len()
                .checked_mul(2)
                .and_then(|bytes| bytes.checked_add(2))
                .ok_or_else(|| {
                    cassie_runtime::CassieError::ResourceLimit(
                        "EXISTS field spelling overflow".into(),
                    )
                })?;
            columns.try_push_with_result(bytes, || {
                Ok::<_, cassie_runtime::CassieError>(
                    crate::sql::ColumnIdentifierPath::stored_field_key(name),
                )
            })?;
        }
        Ok(())
    }
    super::check_timeout(context.controls)?;
    match source {
        QuerySource::Collection(name) => {
            let (schema, _memory) = context
                .cassie
                .catalog
                .clone_schema_with_controls(name, context.controls)?;
            if let Some(schema) = schema {
                append(
                    context,
                    schema.fields.iter().map(|field| field.name.as_str()),
                    columns,
                )?;
            }
        }
        QuerySource::Cte(name) => {
            if let Some(relation) = context.cte_context.get(name) {
                append(
                    context,
                    relation.fields.iter().map(|field| field.name.as_str()),
                    columns,
                )?;
            }
        }
        QuerySource::Aliased { source, .. } => collect_source_columns(context, source, columns)?,
        QuerySource::Join { left, right, .. } => {
            collect_source_columns(context, left, columns)?;
            collect_source_columns(context, right, columns)?;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
#[path = "exists_correlated_retention_tests.rs"]
mod retention_tests;

#[cfg(test)]
#[path = "exists_correlated_joined_tests.rs"]
mod joined_tests;

#[cfg(test)]
#[path = "exists_ancestor_tests.rs"]
mod ancestor_tests;

#[cfg(test)]
mod cte_identity_tests {
    #[test]
    fn should_render_resolved_cte_data_for_correlated_outer_fields() {
        // Arrange
        let source = super::QuerySource::Cte("part.one".into());

        // Act
        let qualifier = super::outer_qualifier(&source);

        // Assert
        assert_eq!(qualifier.as_deref(), Some("\"part.one\""));
    }
}
