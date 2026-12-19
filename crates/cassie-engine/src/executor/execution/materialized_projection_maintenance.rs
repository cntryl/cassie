use std::fmt::Display;
use std::time::Instant;

use super::{catalog, Cassie, QueryError};
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;

const MATERIALIZED_PROJECTION_ARTIFACT: &str = "materialized_projection";

pub(super) fn mark_source_projections_stale(
    cassie: &Cassie,
    source: &str,
) -> Result<(), QueryError> {
    let source = cassie
        .catalog
        .get_schema(source)
        .map_or_else(|| source.to_string(), |schema| schema.collection);
    let canonical_source = cassie.midge.canonical_collection_name(&source);
    let affected = cassie
        .catalog
        .list_projection_metadata()
        .into_iter()
        .filter(|projection| {
            projection
                .materialized
                .as_ref()
                .is_some_and(|materialized| {
                    cassie
                        .midge
                        .materialized_projection_uses_source(materialized, &canonical_source)
                })
        })
        .map(|projection| projection.collection)
        .collect::<Vec<_>>();
    if affected.is_empty() {
        return Ok(());
    }

    let generation = cassie
        .midge
        .collection_generation(&source)
        .map_err(QueryError::from)?;
    if let Err(error) = crate::executor::check_materialized_projection_maintenance_failure_point() {
        record_failure_and_sync(cassie, &source, generation, &error);
        return Ok(());
    }

    // The live catalog check follows an acknowledged native publication.
    let completion = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    for projection in affected {
        cassie
            .runtime
            .record_projection_stale_mark(projection.clone());
        match cassie
            .midge
            .persist_materialized_projection_stale_mark(&projection, &source)
        {
            Ok(Some((previous, updated))) => {
                cassie.catalog.publish_materialized_projection_stale_mark(
                    &projection,
                    previous,
                    updated,
                    &completion,
                );
            }
            Ok(None) => {}
            Err(error) => {
                record_failure_and_sync(cassie, &source, generation, &error);
                return Ok(());
            }
        }
    }

    let _ = cassie
        .midge
        .clear_materialized_projection_maintenance_debt(&source, generation);
    let _ = sync_debt_catalog(cassie, &source);
    Ok(())
}

fn record_failure_and_sync(cassie: &Cassie, source: &str, generation: u64, error: &impl Display) {
    let error = cassie_storage::StorageError::Execution(error.to_string());
    let _ = cassie
        .midge
        .record_materialized_projection_maintenance_failure(source, generation, &error);
    let _ = sync_debt_catalog(cassie, source);
}

pub(super) fn sync_debt_catalog(cassie: &Cassie, source: &str) -> Result<(), QueryError> {
    let Some(debt) = cassie
        .midge
        .maintenance_debt_for(source, MATERIALIZED_PROJECTION_ARTIFACT)
        .map_err(QueryError::from)?
    else {
        cassie
            .catalog
            .unregister_maintenance_debt(source, MATERIALIZED_PROJECTION_ARTIFACT);
        return Ok(());
    };
    cassie
        .catalog
        .register_maintenance_debt(catalog::MaintenanceDebtMeta::new(
            debt.collection,
            debt.artifact,
            debt.target_generation,
            debt.retry_count,
            debt.last_error,
        ));
    Ok(())
}
