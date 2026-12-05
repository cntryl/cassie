use std::collections::BTreeSet;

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

    let Some((projection_name, output_collection, schema)) =
        covered_analytical_projection(cassie, source, plan)
    else {
        if let Some((projection, reason)) = analytical_projection_fallback(cassie, source, plan) {
            cassie
                .runtime
                .record_mixed_execution_fallback(projection, reason);
        }
        return Ok(None);
    };

    #[cfg(test)]
    tests::after_output_selection();

    let mut rewritten = plan.clone();
    rewritten.source = QuerySource::Collection(
        crate::sql::IdentifierPath::parse(&output_collection).map_err(QueryError::General)?,
    );
    rewritten.collection.clone_from(&output_collection);
    let rows = cassie.catalog.with_analytical_output_schema(
        output_collection,
        schema,
        env.controls,
        || super::execute_plan_with_outer_row(env, &rewritten, cte_context, None),
    )?;
    cassie
        .runtime
        .record_mixed_execution_optimized(projection_name);
    Ok(Some(rows))
}

fn analytical_projection_fallback(
    cassie: &Cassie,
    source: &str,
    plan: &LogicalPlan,
) -> Option<(String, String)> {
    let needed = plan_needed_columns(plan)?;
    analytical_projection_candidates(cassie, source).find_map(|candidate| {
        if materialized_projection_maintenance_pending(cassie, source) {
            return Some((candidate.collection, "maintenance_pending".to_string()));
        }
        let Some(projection) = statement_projection(cassie, &candidate, source) else {
            return Some((candidate.collection, "stale-or-unverified".to_string()));
        };
        let materialized = projection.materialized.as_ref()?;
        let output = fresh_output(cassie, &projection, &materialized.source_collections);
        if output.is_none_or(|name| {
            verified_output_schema(cassie, name, &materialized.output_schema).is_none()
        }) {
            return Some((projection.collection, "stale-or-unverified".to_string()));
        }
        let output_fields = materialized
            .output_schema
            .fields
            .iter()
            .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name))
            .collect::<BTreeSet<_>>();
        if needed.iter().all(|field| output_fields.contains(field)) {
            None
        } else {
            Some((projection.collection, "coverage-mismatch".to_string()))
        }
    })
}

fn covered_analytical_projection(
    cassie: &Cassie,
    source: &str,
    plan: &LogicalPlan,
) -> Option<(String, String, crate::types::Schema)> {
    if plan.command.is_some()
        || plan.distinct
        || !plan.distinct_on.is_empty()
        || !plan.group_by.is_empty()
        || plan.having.is_some()
        || plan.set.is_some()
    {
        return None;
    }

    let needed = plan_needed_columns(plan)?;
    analytical_projection_candidates(cassie, source).find_map(|candidate| {
        if materialized_projection_maintenance_pending(cassie, source) {
            return None;
        }
        let projection = statement_projection(cassie, &candidate, source)?;
        let materialized = projection.materialized.as_ref()?;
        let output = fresh_output(cassie, &projection, &materialized.source_collections)?;
        if !super::materialized_projection::preserves_base_columns(
            cassie,
            &projection.collection,
            &materialized.query,
            source,
            &needed,
        ) {
            return None;
        }
        let output_fields = materialized
            .output_schema
            .fields
            .iter()
            .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name))
            .collect::<BTreeSet<_>>();
        if !needed.iter().all(|field| output_fields.contains(field)) {
            return None;
        }
        let schema = verified_output_schema(cassie, output, &materialized.output_schema)?;
        Some((projection.collection.clone(), output.to_string(), schema))
    })
}

fn analytical_projection_candidates<'a>(
    cassie: &Cassie,
    source: &'a str,
) -> impl Iterator<Item = catalog::ProjectionMeta> + 'a {
    cassie
        .catalog
        .list_projection_metadata()
        .into_iter()
        .filter(move |projection| is_analytical_source(projection, source))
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
) -> Option<catalog::ProjectionMeta> {
    if candidate.freshness != catalog::ProjectionFreshness::Fresh {
        return None;
    }
    let output = candidate.active_output_collection()?;
    let projection = cassie
        .midge
        .statement_projection_metadata(&candidate.collection)
        .ok()??;
    // Live activation and publication are selection gates. After selection
    // execution binds the internal collection using the verified snapshot.
    (is_analytical_source(&projection, source)
        && projection.active_output_collection() == Some(output)
        && cassie.catalog.exists(output))
    .then_some(projection)
}

fn fresh_output<'a>(
    cassie: &Cassie,
    projection: &'a catalog::ProjectionMeta,
    sources: &[String],
) -> Option<&'a str> {
    if projection.freshness != catalog::ProjectionFreshness::Fresh || sources.is_empty() {
        return None;
    }
    let active = projection.active_version.as_ref()?;
    let version = projection.versions.iter().find(|version| {
        &version.version_id == active && version.state == catalog::ProjectionVersionState::Active
    })?;
    let evidence = version.source_generations.as_ref()?;
    if evidence.len() != sources.len()
        || !sources.iter().all(|source| {
            cassie
                .midge
                .statement_projection_source_generation(source)
                .is_ok_and(|generation| {
                    generation.is_some_and(|generation| evidence.get(source) == Some(&generation))
                })
        })
    {
        return None;
    }
    Some(&version.output_collection)
}

fn verified_output_schema(
    cassie: &Cassie,
    output: &str,
    definition: &crate::types::Schema,
) -> Option<crate::types::Schema> {
    let schema = cassie
        .midge
        .statement_projection_output_schema(output)
        .ok()??;
    let same_shape = schema.fields.len() == definition.fields.len()
        && schema
            .fields
            .iter()
            .zip(&definition.fields)
            .all(|(stored, expected)| {
                stored.name == expected.name && stored.data_type == expected.data_type
            });
    same_shape.then_some(schema)
}

fn materialized_projection_maintenance_pending(cassie: &Cassie, source: &str) -> bool {
    cassie
        .midge
        .has_materialized_projection_maintenance_debt(source)
        .unwrap_or(true)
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
