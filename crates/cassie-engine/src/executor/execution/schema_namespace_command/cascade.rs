//! What a cascaded schema drop takes along beside the relations of the schema.

use super::{object_in_schema, Cassie, QueryError};
use crate::executor::execution::rollups;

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
