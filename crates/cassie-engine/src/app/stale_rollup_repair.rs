//! Earlier versions kept the stored rollups of a table that was dropped or
//! renamed, so they came back with the next start and could answer queries on a
//! later table with the same name.

use super::Cassie;
use crate::catalog::{RollupMeta, RollupState};
use cassie_runtime::CassieError;

impl Cassie {
    /// Forgets the stored rollups whose source table is gone, and marks those
    /// stale that were built from an earlier table with the name of their
    /// source. Queries then read the table until the rollup is refreshed.
    ///
    /// A refresh makes the output of a rollup or a materialized projection
    /// anew, so a stop in between leaves it missing. The rollups built on that
    /// output stay: the next refresh brings it back.
    pub(super) fn repair_stale_rollups(
        &self,
        mut rollups: Vec<RollupMeta>,
    ) -> Result<Vec<RollupMeta>, CassieError> {
        // Without a rollup and its output, those built on it are orphans too.
        while let Some(orphan) = self.find_orphan(&rollups)? {
            let rollup = rollups.swap_remove(orphan);
            self.remove_orphan(&rollup)?;
        }
        for rollup in &mut rollups {
            if rollup.state != RollupState::Stale && self.is_older_than_source(rollup)? {
                rollup.state = RollupState::Stale;
                self.midge.put_rollup(rollup)?;
            }
        }
        Ok(rollups)
    }

    fn find_orphan(&self, rollups: &[RollupMeta]) -> Result<Option<usize>, CassieError> {
        for (index, rollup) in rollups.iter().enumerate() {
            let source = &rollup.source_collection;
            let is_maintained = rollups
                .iter()
                .any(|other| other.output_collection == *source)
                || self
                    .catalog
                    .materialized_projection_for_output(source)
                    .is_some();
            if !is_maintained && self.midge.current_row_schema_identity(source)?.is_none() {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    /// The record goes last, so a startup that stopped in between still finds
    /// the output table.
    fn remove_orphan(&self, rollup: &RollupMeta) -> Result<(), CassieError> {
        let output = &rollup.output_collection;
        tracing::warn!(
            rollup = %rollup.name,
            table = %rollup.source_collection,
            "the rollup of a dropped or renamed table is removed: create it again if needed"
        );
        if self.midge.current_row_schema_identity(output)?.is_some() {
            if let Err(error) = self.midge.drop_collection(output) {
                tracing::warn!(
                    table = %output,
                    %error,
                    "the output of a removed rollup stays: drop it"
                );
            } else {
                let _ = self.catalog.unregister_collection(output);
            }
        }
        self.midge.delete_rollup(&rollup.name)?;
        Ok(())
    }

    /// Identities only grow, and a full refresh makes the output table anew.
    fn is_older_than_source(&self, rollup: &RollupMeta) -> Result<bool, CassieError> {
        let source = self
            .midge
            .current_row_schema_identity(&rollup.source_collection)?;
        let output = self
            .midge
            .current_row_schema_identity(&rollup.output_collection)?;
        Ok(match (source, output) {
            (None, _) => true,
            (Some(source), Some(output)) => output != 0 && source > output,
            // A refresh records that it replaces the output before it does so.
            // A ready rollup without one comes from an interrupted drop.
            (Some(_), None) => rollup.state == RollupState::Ready,
        })
    }
}
