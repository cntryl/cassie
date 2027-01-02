//! Earlier versions kept the stored rollups of a table that was dropped or
//! renamed, so they came back with the next start and could answer queries on a
//! later table with the same name.

use super::Cassie;
use crate::catalog::{RollupMeta, RollupState};
use cassie_runtime::CassieError;

impl Cassie {
    /// Forgets a stored rollup whose source table is gone, and marks one stale
    /// that was built from an earlier table with the name of its source.
    /// Queries then read the table until the rollup is refreshed.
    ///
    /// The record goes last, so a startup that stopped in between still finds
    /// the output table.
    pub(super) fn repair_stale_rollup(
        &self,
        mut rollup: RollupMeta,
    ) -> Result<Option<RollupMeta>, CassieError> {
        let source = self
            .midge
            .current_row_schema_identity(&rollup.source_collection)?;
        let output = self
            .midge
            .current_row_schema_identity(&rollup.output_collection)?;
        let Some(source) = source else {
            tracing::warn!(
                rollup = %rollup.name,
                table = %rollup.source_collection,
                "the rollup of a dropped or renamed table is removed: create it again if needed"
            );
            if output.is_some() {
                if let Err(error) = self.midge.drop_collection(&rollup.output_collection) {
                    tracing::warn!(
                        table = %rollup.output_collection,
                        %error,
                        "the output of a removed rollup stays: drop it"
                    );
                } else {
                    let _ = self
                        .catalog
                        .unregister_collection(&rollup.output_collection);
                }
            }
            self.midge.delete_rollup(&rollup.name)?;
            return Ok(None);
        };
        // Identities only grow, and a refresh makes the output table anew.
        let built_before_source = output.is_some_and(|output| output != 0 && source > output);
        if built_before_source && rollup.state != RollupState::Stale {
            rollup.state = RollupState::Stale;
            self.midge.put_rollup(&rollup)?;
        }
        Ok(Some(rollup))
    }
}
