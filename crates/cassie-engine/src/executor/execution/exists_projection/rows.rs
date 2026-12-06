//! Resolve deferred SELECT nodes with an admitted actual outer-row view.
use super::super::source::SourceExecutionEnv;
use super::super::{
    Batch, BatchRow, CteContext, ExistsResolutionContext, Expr, QueryError, SelectItem,
};
use super::{admission, check_timeout};

pub(in crate::executor::execution) fn project(
    env: &SourceExecutionEnv<'_>,
    context: &CteContext,
    source: &crate::sql::QuerySource,
    batches: Vec<Batch>,
    projection: &[SelectItem],
    search: Option<&crate::executor::filter::SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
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
            };
            let resolve = |expr: &Expr,
                           local_args: Option<
                &std::collections::HashMap<String, crate::types::Value>,
            >| {
                super::super::resolve_exists_expr_with_local_args(&context, expr, local_args)
            };
            let result = crate::executor::projection::project_batches_resolving_exists(
                vec![vec![row]],
                projection,
                env.params,
                search,
                env.user_functions,
                env.session,
                &resolve,
            )?;
            projected.extend(result.into_iter().flatten());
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
    let named_values = super::super::exists_correlated::named_values_columns(source);
    let _qualifier_scratch = if let Some((alias, _)) = named_values {
        admission::reserve_clone(&alias, env.controls)?
    } else {
        admission::reserve_clone(&source, env.controls)?
    };
    let names: &[String] = named_values.map_or(&[], |(_, names)| names);
    let qualifier = super::super::exists_correlated::outer_qualifier(source);
    let memory = if names.is_empty() {
        admission::reserve_clone(&(row.entries(), row.aliases(), &qualifier), env.controls)?
    } else {
        admission::reserve_clone(
            &(row.entries(), row.aliases(), &qualifier, names),
            env.controls,
        )?
    };
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(row.entries().len())
        .map_err(|error| allocation(&error))?;
    for (name, value) in row.entries() {
        check_timeout(env.controls)?;
        let name = super::super::outer_names::outer_field_name(
            &env.cassie.catalog,
            source,
            qualifier.as_deref(),
            name,
        );
        entries.push((name, value.clone()));
    }
    let alias_count = row
        .aliases()
        .len()
        .checked_mul(2)
        .and_then(|count| count.checked_add(names.len()))
        .ok_or_else(|| crate::app::CassieError::ResourceLimit("EXISTS alias count overflow".into()))?;
    let mut aliases = Vec::new();
    aliases
        .try_reserve_exact(alias_count)
        .map_err(|error| allocation(&error))?;
    if let (Some((_, names)), Some(qualifier)) = (named_values, qualifier.as_deref()) {
        append_named_values_aliases(&mut aliases, row, qualifier, names, env.controls)?;
    }
    for (name, index) in row.aliases() {
        check_timeout(env.controls)?;
        aliases.push((name.clone(), *index));
        let literal = row.entries().get(*index).and_then(|(field, _)| {
            super::super::outer_names::literal_outer_alias(&env.cassie.catalog, source, name, field)
        });
        if let Some(literal) = literal.filter(|literal| literal != name) {
            aliases.push((literal, *index));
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

fn append_named_values_aliases(
    aliases: &mut Vec<(String, usize)>,
    row: &BatchRow,
    qualifier: &str,
    names: &[String],
    controls: &crate::runtime::QueryExecutionControls,
) -> Result<(), QueryError> {
    let mut slots = Vec::new();
    slots
        .try_reserve_exact(names.len())
        .map_err(|error| allocation(&error))?;
    slots.resize(names.len(), None);
    let entries = row
        .entries()
        .iter()
        .enumerate()
        .map(|(index, (name, _))| (name, index));
    let aliases_by_slot = row.aliases().iter().map(|(name, index)| (name, *index));
    for (physical, index) in entries.chain(aliases_by_slot) {
        check_timeout(controls)?;
        let ordinal = physical
            .strip_prefix(qualifier)
            .and_then(|field| field.strip_prefix(".column"))
            .and_then(|field| field.parse::<usize>().ok())
            .and_then(|ordinal| ordinal.checked_sub(1))
            .filter(|_| index < row.entries().len());
        if let Some(slot) = ordinal.and_then(|ordinal| slots.get_mut(ordinal)) {
            slot.get_or_insert(index);
        }
    }
    for (name, index) in names.iter().zip(slots) {
        check_timeout(controls)?;
        if let Some(index) = index {
            aliases.push((name.clone(), index));
        }
    }
    Ok(())
}

fn allocation(error: &std::collections::TryReserveError) -> QueryError {
    crate::app::CassieError::ResourceLimit(format!("unable to retain EXISTS output: {error}"))
        .into()
}
