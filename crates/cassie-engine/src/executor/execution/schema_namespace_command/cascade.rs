//! What a cascaded schema drop takes along beside the relations of the schema.

use super::super::{dependent_views_for_drop, drop_stored_view};
use super::{object_in_schema, Cassie, QueryError};
use crate::executor::execution::{rollups, sequence_default_dependents};

/// Drops the views of other schemas that read a relation of `schema`, and the
/// column defaults there that draw from one of its sequences.
pub(super) fn drop_outside_dependents(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    let catalog = &cassie.catalog;
    let tables = catalog
        .list_collections_canonical()
        .into_iter()
        .map(|table| table.name);
    let views = catalog.list_views().into_iter().map(|view| view.name);
    let materialized = catalog
        .list_projection_metadata_matching(|projection| projection.materialized.is_some())
        .into_iter()
        .map(|projection| projection.collection);
    let relations = tables
        .chain(views)
        .chain(materialized)
        .filter(|name| object_in_schema(name, schema))
        .collect::<Vec<_>>();
    for relation in &relations {
        for view in dependent_views_for_drop(cassie, relation, None) {
            drop_stored_view(cassie, &view)?;
        }
    }
    sequence_default_dependents::drop_outside_schema(cassie, schema)
}

/// Drops the rollups and retention policies of `schema`. Their tables can be
/// in another schema and stay.
pub(super) fn drop_maintained_objects(cassie: &Cassie, schema: &str) -> Result<(), QueryError> {
    for rollup in cassie.catalog.list_rollups() {
        if object_in_schema(&rollup.name, schema) {
            // It can have left with the rollup that it was built on.
            rollups::drop_rollup_data(cassie, &rollup.name, true)?;
        }
    }
    for policy in cassie.catalog.list_retention_policies() {
        if object_in_schema(&policy.name, schema) {
            cassie
                .midge
                .delete_retention_policy(&policy.name)
                .map_err(QueryError::from)?;
            cassie.catalog.unregister_retention_policy(&policy.name);
        }
    }
    Ok(())
}
