//! Engine entry point for conflict scopes of ordinary transactional table and schema publication.

use super::Catalog;
use crate::catalog::DatabaseMeta;
use cassie_catalog::state::capture;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

impl Catalog {
    /// The scoped base and both candidate catalogs are stable while the caller
    /// owns the publication gates. Cases with untracked dependencies keep the
    /// original database-wide conflict boundary.
    pub(crate) fn can_rebase_table_publication(
        &self,
        base: &Self,
        staged: &Self,
        owner: &DatabaseMeta,
        row_collections: &[String],
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        capture::can_rebase_table_publication(
            &self.state,
            &base.state,
            &staged.state,
            owner,
            row_collections,
            &super::SnapshotCaptureControls(controls),
        )
    }
}

#[cfg(test)]
#[path = "ddl_rebase_tests.rs"]
mod tests;
