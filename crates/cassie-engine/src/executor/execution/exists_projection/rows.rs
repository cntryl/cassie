//! Resolve deferred SELECT nodes with an admitted actual outer-row view.
use std::mem::size_of;

use crate::executor::filter::evaluation::ProjectionValueContext;
use crate::executor::projection::{CompiledProjection, OutputRows};
use crate::sql::QuerySource;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::memory::retained::{add, lookup_bytes, mul};

use super::super::projection_handoff::ProjectionOutputMemory;
use super::super::source::SourceExecutionEnv;
use super::super::subquery_runs::Subqueries;
use super::super::{
    Batch, BatchRow, CteContext, ExistsResolutionContext, Expr, QueryError, SelectItem,
};
use super::{admission, check_timeout};
use crate::executor::batch::rows_bytes;

pub(in crate::executor::execution) fn project(
    env: &SourceExecutionEnv<'_>,
    context: &CteContext,
    source: &crate::sql::QuerySource,
    batches: Vec<Batch>,
    projection: &[SelectItem],
    search: Option<&crate::executor::filter::SearchContext>,
    memory: &mut ProjectionOutputMemory,
) -> Result<Vec<Batch>, QueryError> {
    let projection = CompiledProjection::of(projection);
    let subqueries = Subqueries::of(source, projection.expressions());
    let mut shared = OutputRows::default();
    let mut output = Vec::new();
    output
        .try_reserve_exact(batches.len())
        .map_err(|error| allocation(&error))?;
    for batch in batches {
        let mut projected = Vec::new();
        projected
            .try_reserve_exact(batch.len())
            .map_err(|error| allocation(&error))?;
        for row in batch {
            check_timeout(env.controls)?;
            let outer = outer_row(env, source, &row)?;
            let before = rows_bytes([&row])?;
            let context = ExistsResolutionContext {
                cassie: env.cassie,
                session: env.session,
                binding_context: env.binding_context,
                cte_context: context,
                user_functions: env.user_functions,
                params: env.params,
                parameter_type_oids: env.parameter_type_oids,
                controls: env.controls,
                outer_row: Some(&outer),
                subqueries: Some(&subqueries),
            };
            let resolve = |expr: &Expr,
                           local_args: Option<
                &std::collections::HashMap<String, crate::types::Value>,
            >| {
                super::super::resolve_exists_expr_with_local_args(&context, expr, local_args)
            };
            let evaluation = ProjectionValueContext {
                params: env.params,
                search,
                functions: env.user_functions,
                session: env.session,
                resolver: Some(&resolve),
            };
            let result = memory.charge_values(|charge| {
                projection.project(&row, &evaluation, &mut shared, charge)
            })?;
            memory.charge(before, rows_bytes([&result])?)?;
            projected.push(result);
        }
        output.push(projected);
    }
    Ok(output)
}

pub(in crate::executor::execution) fn outer_row(
    env: &SourceExecutionEnv<'_>,
    source: &crate::sql::QuerySource,
    row: &BatchRow,
) -> Result<BatchRow, QueryError> {
    let mut values_columns = AccountedVec::try_new(env.controls)?;
    let values_only = collect_values_columns(env, source, &mut values_columns)?;
    let (columns, columns_memory) = values_columns.into_parts();
    let _columns_memory = columns_memory;
    let mut values_columns = columns;
    resolve_values_slots(&mut values_columns, row, env.controls)?;
    let _qualifier_scratch = match (
        super::super::exists_correlated::named_values_columns(source),
        values_only,
    ) {
        (Some((alias, _)), _) => Some(admission::reserve_clone(&alias, env.controls)?),
        (None, true) => None,
        (None, false) => Some(admission::reserve_clone(&source, env.controls)?),
    };
    let qualifier = super::super::exists_correlated::outer_qualifier(source);
    let mut memory =
        admission::reserve_clone(&(row.entries(), row.aliases(), &qualifier), env.controls)?;
    let alias_count = add(mul(row.aliases().len(), 2)?, values_columns.len())?;
    if !values_columns.is_empty() {
        let names_bytes = values_columns.iter().try_fold(0, |bytes, column| {
            env.controls.check_interruption()?;
            let bytes = add(bytes, AMBIGUOUS_PREFIX.len())?;
            let bytes = add(bytes, column.physical.len())?;
            Ok::<_, QueryError>(add(bytes, column.visible.len())?)
        })?;
        memory.try_grow(add(
            add(
                mul(values_columns.len(), size_of::<(String, usize)>())?,
                names_bytes,
            )?,
            lookup_bytes(add(row.entries().len(), alias_count)?, names_bytes)?,
        )?)?;
    }

    values_columns.sort_unstable_by_key(|column| column.slot);
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(row.entries().len())
        .map_err(|error| allocation(&error))?;
    for (index, (name, value)) in row.entries().iter().enumerate() {
        check_timeout(env.controls)?;
        let name = if let Ok(position) =
            values_columns.binary_search_by_key(&Some(index), |column| column.slot)
        {
            values_columns[position].physical.as_str().into()
        } else {
            super::super::outer_names::outer_field_name(
                &env.cassie.catalog,
                source,
                qualifier.as_deref(),
                name,
            )
            .into()
        };
        entries.push((name, value.clone()));
    }
    let mut aliases = Vec::new();
    aliases
        .try_reserve_exact(alias_count)
        .map_err(|error| allocation(&error))?;
    append_values_aliases(&mut aliases, &mut values_columns, env.controls)?;
    for (name, index) in row.aliases() {
        check_timeout(env.controls)?;
        aliases.push((name.clone(), *index));
        let literal = row.entries().get(*index).and_then(|(field, _)| {
            super::super::outer_names::literal_outer_alias(&env.cassie.catalog, source, name, field)
        });
        if let Some(literal) = literal.filter(|literal| literal != name) {
            aliases.push((literal.into(), *index));
        }
    }
    let memory = std::sync::Arc::new(memory);
    let mut outer = BatchRow::with_aliases(entries, aliases)
        .with_optional_data_types(row.shared_data_types())
        .with_query_memory(row.query_memory())
        .with_operator_memory(row.operator_memory());
    if let Some(ancestor) = row.outer_scope() {
        outer = outer.with_outer_scope(std::sync::Arc::clone(ancestor));
    }
    outer.attach_operator_memory(env.controls, memory)?;
    Ok(outer)
}

const AMBIGUOUS_PREFIX: &str = "__cassie_ambiguous__.";

struct ValuesColumn<'a> {
    physical: String,
    visible: &'a str,
    slot: Option<usize>,
}

/// Visits only the visible source tree, leaving inner SELECTs and VALUES bodies unloaded.
fn collect_values_columns<'a>(
    env: &SourceExecutionEnv<'_>,
    source: &'a QuerySource,
    columns: &mut AccountedVec<ValuesColumn<'a>>,
) -> Result<bool, QueryError> {
    env.controls.check_interruption()?;
    if let Some((alias, names)) = super::super::exists_correlated::named_values_columns(source) {
        let _scratch = admission::reserve_clone(&alias, env.controls)?;
        let qualifier = cassie_binder::aliases::qualifier(alias);
        let name_bytes = add(mul(qualifier.len(), 2)?, 64)?;
        for (ordinal, visible) in names.iter().enumerate() {
            env.controls.check_interruption()?;
            columns.try_push_with(name_bytes, || ValuesColumn {
                physical: format!("{qualifier}.column{}", ordinal + 1),
                visible,
                slot: None,
            })?;
        }
        return Ok(true);
    }
    match source {
        QuerySource::Join { left, right, .. } => {
            let left = collect_values_columns(env, left, columns)?;
            let right = collect_values_columns(env, right, columns)?;
            Ok(left && right)
        }
        QuerySource::TableSample { source, .. } => collect_values_columns(env, source, columns),
        QuerySource::Values { .. } => Ok(true),
        _ => Ok(false),
    }
}

fn resolve_values_slots(
    columns: &mut [ValuesColumn<'_>],
    row: &BatchRow,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), QueryError> {
    if columns.is_empty() {
        return Ok(());
    }
    columns.sort_unstable_by(|left, right| left.physical.cmp(&right.physical));
    let entries = row
        .entries()
        .iter()
        .enumerate()
        .map(|(index, (name, _))| (name, index));
    let aliases = row.aliases().iter().map(|(name, index)| (name, *index));
    for (name, index) in entries.chain(aliases) {
        controls.check_interruption()?;
        if index >= row.entries().len() {
            continue;
        }
        let found = columns.binary_search_by(|column| column.physical.as_str().cmp(name));
        if let Ok(position) = found {
            columns[position].slot.get_or_insert(index);
        }
    }
    Ok(())
}

fn append_values_aliases(
    aliases: &mut Vec<(crate::types::ColumnName, usize)>,
    columns: &mut [ValuesColumn<'_>],
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), QueryError> {
    columns.sort_unstable_by(|left, right| left.visible.cmp(right.visible));
    for columns in columns.chunk_by(|left, right| left.visible == right.visible) {
        controls.check_interruption()?;
        let Some(index) = columns.iter().find_map(|column| column.slot) else {
            continue;
        };
        let name = columns[0].visible;
        if columns.len() == 1 {
            aliases.push((name.into(), index));
        } else {
            aliases.push((format!("{AMBIGUOUS_PREFIX}{name}").into(), index));
        }
    }
    Ok(())
}

fn allocation(error: &std::collections::TryReserveError) -> QueryError {
    cassie_runtime::CassieError::ResourceLimit(format!("unable to retain EXISTS output: {error}"))
        .into()
}
