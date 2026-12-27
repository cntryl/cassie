use super::{
    combine_rows, qualify_row, BatchRow, CteContext, QueryError, QuerySource, SourceExecutionEnv,
    Value,
};
use crate::types::row_identity::is_row_identity_column;

fn source_fields(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    namespace: &std::collections::HashMap<String, Vec<crate::types::FieldSchema>>,
) -> Result<Vec<crate::types::FieldSchema>, cassie_runtime::CassieError> {
    let copy;
    let _memory;
    let source = if has_local_ctes(source) {
        let bytes = crate::sql::parse_analysis::source_clone_bytes(source, env.controls)?;
        _memory = env
            .controls
            .reserve_query_memory(cassie_runtime::memory::retained::mul(bytes, 2)?)?;
        let mut pruned = source.clone();
        prune_source(&mut pruned, env.controls)?;
        copy = pruned;
        &copy
    } else {
        source
    };
    let mut fields = crate::sql::binder::source_row_fields(
        source,
        namespace,
        &env.cassie.catalog,
        env.user_functions,
    )?;
    fields.extend(crate::catalog::virtual_tableoid::source_field(source));
    Ok(fields)
}

fn has_local_ctes(source: &QuerySource) -> bool {
    match source {
        QuerySource::Subquery { select, .. } => {
            !select.ctes.is_empty() || has_local_ctes(&select.source)
        }
        QuerySource::Aliased { source, .. } => has_local_ctes(source),
        QuerySource::Join { left, right, .. } => has_local_ctes(left) || has_local_ctes(right),
        _ => false,
    }
}

fn prune_source(
    source: &mut QuerySource,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), cassie_runtime::CassieError> {
    controls.check_interruption()?;
    match source {
        QuerySource::Subquery { select, .. } => prune_select(select, controls)?,
        QuerySource::Aliased { source, .. } => prune_source(source, controls)?,
        QuerySource::Join { left, right, .. } => {
            prune_source(left, controls)?;
            prune_source(right, controls)?;
        }
        _ => {}
    }
    Ok(())
}

fn prune_select(
    select: &mut crate::sql::ast::SelectStatement,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), cassie_runtime::CassieError> {
    let live = cassie_planner::used(&cassie_planner::SelectParts::of(select), controls)?;
    let mut index = 0;
    select.ctes.retain(|_| {
        let reached = live.contains(index);
        index += 1;
        reached
    });
    drop(live);
    for cte in &mut select.ctes {
        let (first, second) = match &mut cte.query {
            crate::sql::ast::CteQuery::Simple(statement) => (statement, None),
            crate::sql::ast::CteQuery::Recursive {
                base, recursive, ..
            } => (base, Some(recursive)),
        };
        for statement in std::iter::once(first).chain(second) {
            if let crate::sql::ast::QueryStatement::Select(select) = &mut statement.statement {
                prune_select(select, controls)?;
            }
        }
    }
    prune_source(&mut select.source, controls)?;
    if let Some(set) = &mut select.set {
        prune_select(&mut set.right, controls)?;
    }
    Ok(())
}

pub(super) fn null_row(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    context: &CteContext,
) -> Result<BatchRow, QueryError> {
    if let QuerySource::Join { left, right, .. } = source {
        let left = null_row(env, left, context)?;
        let right = null_row(env, right, context)?;
        if left.operator_memory().is_some() || right.operator_memory().is_some() {
            let bytes = super::source_join::combined_row_bytes(&left, &right)?;
            let memory = std::sync::Arc::new(env.controls.reserve_query_memory(
                cassie_runtime::memory::retained::add(
                    bytes,
                    std::mem::size_of::<cassie_runtime::controls::QueryMemoryReservation>()
                        + 2 * std::mem::size_of::<usize>(),
                )?,
            )?);
            return Ok(combine_rows(&left, &right)?
                .with_query_memory(Some(std::sync::Arc::clone(&memory)))
                .retain_operator_memory(env.controls, memory)?);
        }
        return combine_rows(&left, &right);
    }
    let namespace = super::super::cte::context_fields(context, env.controls)?;
    let inferred_copy = if let QuerySource::Cte(name) = unaliased(source) {
        let _name_memory = env.controls.reserve_query_memory(name.len())?;
        context
            .get(name)
            .map(|relation| {
                super::super::cte::source_fields_bytes(&relation.fields)
                    .and_then(|bytes| env.controls.reserve_query_memory(bytes).map_err(Into::into))
            })
            .transpose()?
    } else {
        None
    };
    // Rows hold the columns of an aliased source under the names that the
    // source gives them, whatever the alias calls them.
    let mut fields = source_fields(env, unaliased(source), &namespace)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let scanned = is_scanned_relation(env, unaliased(source));
    if scanned && fields.iter().all(|field| field.name != "_id") {
        // Scanned rows start with the identity that a declared `id` hides.
        // Without it here, `_id` would find the identity of the other side's
        // row.
        fields.insert(
            0,
            crate::types::FieldSchema {
                name: "_id".to_owned(),
                data_type: crate::types::DataType::Text,
                nullable: true,
            },
        );
    }
    if let (QuerySource::Collection(name), Some(columns)) = (unaliased(source), env.columns) {
        // A materialized output is read whole, including its physical identity.
        if !env.cassie.catalog.is_materialized_projection(name) {
            fields
                .retain(|field| is_row_identity_column(&field.name) || columns.reads(&field.name));
        }
    }
    if let (QuerySource::Cte(name), Some(memory)) = (unaliased(source), inferred_copy) {
        return aliased_cte_template(env, source, fields, memory, name);
    }
    if super::super::dispatch::source_has_cte_boundary(source) {
        if let QuerySource::Subquery { alias, .. } = unaliased(source) {
            let memory = env
                .controls
                .reserve_query_memory(super::super::cte::source_fields_bytes(&fields)?)?;
            return aliased_cte_template(env, source, fields, memory, alias);
        }
    }
    let data_types = fields
        .iter()
        .any(|field| field.data_type.travels_with_rows())
        .then(|| {
            fields
                .iter()
                .map(|field| field.data_type.clone())
                .collect::<Vec<_>>()
                .into()
        });
    let row = BatchRow::new(
        fields
            .into_iter()
            .map(|field| (field.name.into(), Value::Null))
            .collect(),
    )
    .with_optional_data_types(data_types);
    let qualifier = source_qualifier(source);
    Ok(match qualifier {
        Some(qualifier) => qualify_row(row, &qualifier),
        None => row,
    })
}

pub(super) fn attach_types(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    context: &CteContext,
    batches: &mut [super::Batch],
) -> Result<(), QueryError> {
    if let QuerySource::TableSample { source, .. } = source {
        return attach_types(env, source, context, batches);
    }
    match source {
        // Aliasing qualifies lookups without changing physical slots. Its inner
        // source already attached the descriptors in the runtime row order.
        QuerySource::Aliased { .. } => return Ok(()),
        QuerySource::Collection(_) if is_scanned_relation(env, source) => {
            // Scans of base and materialized relations include a physical
            // identity. Keep the scan's types in the actual entry order.
            if let Some(types) = batches
                .iter()
                .flatten()
                .next()
                .and_then(BatchRow::shared_data_types)
            {
                for row in batches.iter_mut().flatten() {
                    row.set_data_types(types.clone());
                }
            }
            return Ok(());
        }
        _ => {}
    }
    let namespace = super::super::cte::context_fields(context, env.controls)?;
    let _inferred_copy = if let QuerySource::Cte(name) = unaliased(source) {
        let _name_memory = env.controls.reserve_query_memory(name.len())?;
        context
            .get(name)
            .map(|relation| {
                super::super::cte::source_fields_bytes(&relation.fields)
                    .and_then(|bytes| env.controls.reserve_query_memory(bytes).map_err(Into::into))
            })
            .transpose()?
    } else {
        None
    };
    let fields = source_fields(env, source, &namespace)
        .map_err(|error| QueryError::General(error.to_string()))?;
    if !fields
        .iter()
        .any(|field| field.data_type.travels_with_rows())
    {
        return Ok(());
    }
    let retained = batches.iter().flatten().any(BatchRow::has_lease);
    let memory = if retained {
        use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
        use std::mem::size_of;
        let bytes = fields.iter().try_fold(
            add(
                size_of::<Vec<crate::types::DataType>>() + 2 * size_of::<usize>(),
                mul(fields.len(), size_of::<crate::types::DataType>())?,
            )?,
            |bytes, field| add(bytes, data_type_clone_bytes(&field.data_type)?),
        )?;
        Some(std::sync::Arc::new(env.controls.reserve_query_memory(
            add(
                bytes,
                size_of::<cassie_runtime::controls::QueryMemoryReservation>()
                    + 2 * size_of::<usize>(),
            )?,
        )?))
    } else {
        None
    };
    // Explicit backing avoids reusing the larger FieldSchema allocation through
    // in-place collect, which can retain more type slots than the admitted length.
    let mut types = Vec::new();
    types.try_reserve_exact(fields.len()).map_err(|error| {
        cassie_runtime::CassieError::ResourceLimit(format!(
            "unable to retain source descriptors: {error}"
        ))
    })?;
    for field in fields {
        types.push(field.data_type);
    }
    let types = std::sync::Arc::new(types);
    for row in batches.iter_mut().flatten() {
        if row.has_lease() {
            if let Some(memory) = &memory {
                row.attach_operator_memory(env.controls, std::sync::Arc::clone(memory))?;
            }
        }
        row.set_data_types(types.clone());
    }
    Ok(())
}

fn source_qualifier(source: &QuerySource) -> Option<String> {
    match source {
        QuerySource::Aliased { alias, .. } => Some(cassie_binder::aliases::qualifier(alias)),
        QuerySource::TableSample { source, .. } => source_qualifier(source),
        QuerySource::Collection(name) => Some(name.to_string()),
        QuerySource::Cte(name) => Some(crate::sql::cte_identity::qualifier(name)),
        QuerySource::TableFunction { name, .. } => Some(name.clone()),
        QuerySource::Subquery { alias, .. } => Some(alias.clone()),
        QuerySource::Values { .. } | QuerySource::SingleRow | QuerySource::Join { .. } => None,
    }
}

#[path = "source_template.rs"]
mod template;
use template::known_cte_template;

fn is_scanned_relation(env: &SourceExecutionEnv<'_>, source: &QuerySource) -> bool {
    let QuerySource::Collection(name) = source else {
        return false;
    };
    let catalog = &env.cassie.catalog;
    // A projection's schema is registered under its active output collection.
    // Its public name resolves through projection metadata, and the scan of
    // that output has the same leading physical identity as a table scan.
    catalog.get_view(name).is_none()
        && (catalog.get_schema(name).is_some() || catalog.is_materialized_projection(name))
}

pub(super) fn unaliased(mut source: &QuerySource) -> &QuerySource {
    while let QuerySource::Aliased { source: inner, .. } = source {
        source = inner;
    }
    source
}

fn aliased_cte_template(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    fields: Vec<crate::types::FieldSchema>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
    fallback_qualifier: &str,
) -> Result<BatchRow, QueryError> {
    if let QuerySource::Aliased { alias, .. } = source {
        let (qualifier, _scratch) = super::source_qualification::alias_qualifier(env, alias)?;
        known_cte_template(env, fields, memory, &qualifier)
    } else {
        let _scratch = env
            .controls
            .reserve_query_memory(cassie_runtime::memory::retained::add(
                cassie_runtime::memory::retained::mul(fallback_qualifier.len(), 2)?,
                2,
            )?)?;
        let qualifier = crate::sql::cte_identity::qualifier(fallback_qualifier);
        known_cte_template(env, fields, memory, &qualifier)
    }
}
