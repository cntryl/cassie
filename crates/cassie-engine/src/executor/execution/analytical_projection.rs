use std::collections::BTreeSet;

use cassie_storage::{row_blob::RowSchema, StorageError};

use crate::catalog::metadata::AnalyticalOutputSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_core::types::DataType;

/// The active (non-retired) physical columns of a descriptor, as the catalog compares them.
pub(crate) fn active_descriptor_fields(
    schema: &RowSchema,
) -> impl Iterator<Item = (&str, &DataType)> {
    schema
        .fields
        .iter()
        .filter(|field| !field.retired)
        .map(|field| (field.name.as_str(), &field.data_type))
}

use super::{
    catalog, BatchRow, Cassie, CteContext, Expr, LogicalPlan, PlanExecutionEnv, QueryError,
    QuerySource, SelectItem,
};

pub(super) fn try_execute_analytical_projection(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let cassie = env.cassie;
    let session = env.session;
    let QuerySource::Collection(source) = &plan.source else {
        return Ok(None);
    };
    if session.is_some_and(|session| session.has_collection_changes(source)) {
        return Ok(None);
    }
    if cassie.catalog.is_materialized_projection(source)
        || cassie
            .catalog
            .materialized_projection_for_output(source)
            .is_some()
        || !plan.ctes.is_empty()
    {
        return Ok(None);
    }

    env.controls.check_interruption()?;
    let Some((projection_name, output)) =
        covered_analytical_projection(cassie, source, plan, env.controls)?
    else {
        let fallback = analytical_projection_fallback(cassie, source, plan, env.controls)?;
        env.controls.check_interruption()?;
        if let Some((projection, reason)) = fallback {
            cassie
                .runtime
                .record_mixed_execution_fallback(projection, reason);
        }
        return Ok(None);
    };

    #[cfg(test)]
    tests::after_output_selection();

    env.controls.check_interruption()?;
    let mut rewritten = plan.clone();
    rewritten.source = QuerySource::Collection(
        crate::sql::IdentifierPath::parse(output.collection()).map_err(QueryError::General)?,
    );
    output.collection().clone_into(&mut rewritten.collection);
    let rows = output
        .dispatch(|| super::execute_plan_with_outer_row(env, &rewritten, cte_context, None))?;
    cassie
        .runtime
        .record_mixed_execution_optimized(projection_name);
    Ok(Some(rows))
}

fn analytical_projection_fallback(
    cassie: &Cassie,
    source: &str,
    plan: &LogicalPlan,
    controls: &QueryExecutionControls,
) -> Result<Option<(String, &'static str)>, QueryError> {
    let candidates = analytical_projection_candidates(cassie, source);
    if candidates.is_empty() {
        return Ok(None);
    }
    let Some(needed) = plan_needed_columns(plan) else {
        return Ok(None);
    };
    for candidate in candidates {
        controls.check_interruption()?;
        if optional_projection_evidence(
            cassie
                .midge
                .has_materialized_projection_maintenance_debt(source)
                .map(Some),
        )?
        .unwrap_or(true)
        {
            return Ok(Some((candidate.collection, "maintenance_pending")));
        }
        let Some(projection) = statement_projection(cassie, &candidate, source)? else {
            return Ok(Some((candidate.collection, "stale-or-unverified")));
        };
        let Some(materialized) = projection.materialized.as_ref() else {
            continue;
        };
        let Some(output) = fresh_output(cassie, &projection, &materialized.source_collections)?
        else {
            return Ok(Some((projection.collection, "stale-or-unverified")));
        };
        let proof = verified_output_schema(cassie, output, &materialized.output_schema, controls)?;
        if proof.is_none_or(|schema| {
            !cassie
                .catalog
                .analytical_output_schema_matches(output, active_descriptor_fields(&schema))
        }) {
            return Ok(Some((projection.collection, "stale-or-unverified")));
        }
        if !covers_columns(&materialized.output_schema, &needed) {
            return Ok(Some((projection.collection, "coverage-mismatch")));
        }
    }
    controls.check_interruption()?;
    Ok(None)
}

fn covered_analytical_projection(
    cassie: &Cassie,
    source: &str,
    plan: &LogicalPlan,
    controls: &QueryExecutionControls,
) -> Result<Option<(String, AnalyticalOutputSchema)>, QueryError> {
    if plan.command.is_some()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
    {
        return Ok(None);
    }

    let candidates = analytical_projection_candidates(cassie, source);
    if candidates.is_empty() {
        return Ok(None);
    }
    let Some(needed) = plan_needed_columns(plan) else {
        return Ok(None);
    };
    for candidate in candidates {
        controls.check_interruption()?;
        if optional_projection_evidence(
            cassie
                .midge
                .has_materialized_projection_maintenance_debt(source)
                .map(Some),
        )?
        .unwrap_or(true)
        {
            continue;
        }
        let Some(projection) = statement_projection(cassie, &candidate, source)? else {
            continue;
        };
        let Some(materialized) = projection.materialized.as_ref() else {
            continue;
        };
        let Some(output) = fresh_output(cassie, &projection, &materialized.source_collections)?
        else {
            continue;
        };
        if !super::materialized_projection::preserves_base_columns(
            cassie,
            &projection.collection,
            &materialized.query,
            source,
            &needed,
        ) || !covers_columns(&materialized.output_schema, &needed)
        {
            continue;
        }
        let Some(schema) =
            verified_output_schema(cassie, output, &materialized.output_schema, controls)?
        else {
            continue;
        };
        if let Some(schema) = cassie
            .catalog
            .admit_analytical_output_schema(output, active_descriptor_fields(&schema), controls)?
        {
            return Ok(Some((projection.collection, schema)));
        }
    }
    controls.check_interruption()?;
    Ok(None)
}

fn covers_columns(schema: &crate::types::Schema, needed: &BTreeSet<String>) -> bool {
    let fields = schema
        .fields
        .iter()
        .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name))
        .collect::<BTreeSet<_>>();
    needed.is_subset(&fields)
}

/// The analytical projections over `source`. Most sources have none, so a
/// caller checks this before it walks the plan for the columns it needs.
fn analytical_projection_candidates(cassie: &Cassie, source: &str) -> Vec<catalog::ProjectionMeta> {
    cassie
        .catalog
        .list_projection_metadata_matching(|projection| is_analytical_source(projection, source))
}

fn is_analytical_source(projection: &catalog::ProjectionMeta, source: &str) -> bool {
    projection
        .materialized
        .as_ref()
        .is_some_and(|materialized| {
            materialized
                .options
                .get("analytical")
                .is_some_and(|value| value.eq_ignore_ascii_case("true"))
                && materialized
                    .source_collections
                    .iter()
                    .any(|candidate| candidate == source)
        })
}

fn statement_projection(
    cassie: &Cassie,
    candidate: &catalog::ProjectionMeta,
    source: &str,
) -> Result<Option<catalog::ProjectionMeta>, QueryError> {
    if candidate.freshness != catalog::ProjectionFreshness::Fresh {
        return Ok(None);
    }
    let Some(output) = candidate.active_output_collection() else {
        return Ok(None);
    };
    let Some(projection) = optional_projection_evidence(
        cassie
            .midge
            .statement_projection_metadata(&candidate.collection),
    )?
    else {
        return Ok(None);
    };
    // Live activation and publication are selection gates. After selection
    // execution binds the internal collection using the verified snapshot.
    Ok((is_analytical_source(&projection, source)
        && projection.active_output_collection() == Some(output)
        && cassie.catalog.exists(output))
    .then_some(projection))
}

fn fresh_output<'a>(
    cassie: &Cassie,
    projection: &'a catalog::ProjectionMeta,
    sources: &[String],
) -> Result<Option<&'a str>, QueryError> {
    if projection.freshness != catalog::ProjectionFreshness::Fresh || sources.is_empty() {
        return Ok(None);
    }
    let Some(active) = projection.active_version.as_ref() else {
        return Ok(None);
    };
    let Some(version) = projection.versions.iter().find(|version| {
        &version.version_id == active && version.state == catalog::ProjectionVersionState::Active
    }) else {
        return Ok(None);
    };
    let Some(evidence) = version.source_generations.as_ref() else {
        return Ok(None);
    };
    if evidence.len() != sources.len() {
        return Ok(None);
    }
    for source in sources {
        let Some(generation) = optional_projection_evidence(
            cassie.midge.statement_projection_source_generation(source),
        )?
        else {
            return Ok(None);
        };
        if evidence.get(source) != Some(&generation) {
            return Ok(None);
        }
    }
    Ok(Some(&version.output_collection))
}

fn verified_output_schema(
    cassie: &Cassie,
    output: &str,
    definition: &crate::types::Schema,
    controls: &QueryExecutionControls,
) -> Result<Option<RowSchema>, QueryError> {
    controls.check_interruption()?;
    let proof = cassie.midge.statement_projection_output_row_schema(output);
    controls.check_interruption()?;
    let Some(schema) = optional_projection_evidence(proof)? else {
        return Ok(None);
    };
    let mut active = schema.fields.iter().filter(|field| !field.retired);
    let same_shape = definition.fields.iter().all(|expected| {
        active.next().is_some_and(|stored| {
            stored.name == expected.name && stored.data_type == expected.data_type
        })
    }) && active.next().is_none();
    controls.check_interruption()?;
    Ok(same_shape.then_some(schema))
}

// Projection evidence is optional. A failed check cannot authorize substitution, but
// an interruption or resource refusal must still stop the query.
fn optional_projection_evidence<T>(
    read: Result<Option<T>, StorageError>,
) -> Result<Option<T>, QueryError> {
    match read.map_err(CassieError::from) {
        Ok(evidence) => Ok(evidence),
        Err(
            error @ (CassieError::QueryCanceled
            | CassieError::DeadlineExceeded
            | CassieError::ResourceLimit(_)),
        ) => Err(error.into()),
        Err(_) => Ok(None),
    }
}

fn plan_needed_columns(plan: &LogicalPlan) -> Option<BTreeSet<String>> {
    let mut columns = BTreeSet::new();
    for item in &plan.projection {
        match item {
            SelectItem::Column { name, .. } => {
                columns.insert(crate::sql::ColumnIdentifierPath::reference_field_key(name));
            }
            SelectItem::Wildcard | SelectItem::WindowFunction { .. } => return None,
            SelectItem::Function { function, .. } => {
                for expression in function.expressions() {
                    collect_expr_columns(expression, &mut columns);
                }
            }
            SelectItem::Expr { expr, .. } => collect_expr_columns(expr, &mut columns),
        }
    }
    if let Some(filter) = &plan.filter {
        collect_expr_columns(filter, &mut columns);
    }
    for order in &plan.order {
        collect_expr_columns(&order.expr, &mut columns);
    }
    Some(columns)
}

fn collect_expr_columns(expr: &Expr, columns: &mut BTreeSet<String>) {
    if let Expr::Column(name) = expr {
        columns.insert(crate::sql::ColumnIdentifierPath::reference_field_key(name));
    }
    expr.for_each_child(|child| collect_expr_columns(child, columns));
}

#[cfg(test)]
#[path = "analytical_projection_tests.rs"]
mod tests;
