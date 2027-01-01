//! Engine entry point for conflict scopes of ordinary transactional table and schema publication.

use super::Catalog;
use crate::catalog::DatabaseMeta;
use crate::state::capture;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

impl Catalog {
    /// The scoped base and both candidate catalogs are stable while the caller
    /// owns the publication gates. Cases with untracked dependencies keep the
    /// original database-wide conflict boundary.
    pub fn can_rebase_table_publication(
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

    /// Whether the staged change concerns only temporary tables, which no other
    /// session reads or changes.
    pub fn can_rebase_temporary_tables(
        &self,
        base: &Self,
        staged: &Self,
        owner: &DatabaseMeta,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        capture::can_rebase_temporary_tables(
            &self.state,
            &base.state,
            &staged.state,
            owner,
            &super::SnapshotCaptureControls(controls),
        )
    }

    /// Whether everything committed since `base` is new statistics or, for a
    /// `row_independent` change, row writes of tables it does not depend on.
    /// Such writes alter no definition that
    /// the change could have read, so it needs no tracked dependencies.
    pub fn can_rebase_over_row_writes(
        &self,
        base: &Self,
        staged: &Self,
        owner: &DatabaseMeta,
        row_independent: bool,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        capture::can_rebase_over_row_writes(
            &self.state,
            &base.state,
            &staged.state,
            owner,
            row_independent,
            &super::SnapshotCaptureControls(controls),
        )
    }
}

#[cfg(test)]
#[path = "ddl_rebase_tests.rs"]
mod tests;
