//! The table that a transaction staged rows for, as it was at that time (#2011).
//!
//! A transaction holds no table lock, so another session can alter, replace or
//! truncate the table before COMMIT. The first row staged for a table records
//! what the table was, and COMMIT compares that with what is published then.
//! The record belongs to the staged rows: it follows them through savepoints,
//! statement forks and the transaction's own renames, and goes away with them.

use std::sync::Arc;

use super::catalog_overlay::TransactionCatalogViews;
use super::write_memory::staged_rows;
use super::{CassieSession, CollectionChanges, SessionTransactionState};
use crate::catalog::Catalog;
use cassie_catalog::catalog::table_definition::TableDefinition;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;

#[derive(Debug, Clone, Default)]
pub(super) enum StagedTarget {
    #[default]
    Unrecorded,
    /// The transaction created the table, so no other session can change it.
    Private,
    Published(Arc<PublishedTarget>),
}

/// A table that other sessions can change while the rows wait for COMMIT.
#[derive(Debug)]
pub(crate) struct PublishedTarget {
    table: String,
    definition: TableDefinition,
    binding_revision: u64,
    truncations: u64,
}

impl PublishedTarget {
    fn record(catalog: &Catalog, truncations: u64, collection: &str) -> Option<Self> {
        // A change between the two reads leaves the older revision, and COMMIT
        // then compares the definitions.
        let binding_revision = catalog.binding_revision();
        let (table, definition) = catalog.table_definition(collection)?;
        Some(Self {
            table,
            definition,
            binding_revision,
            truncations,
        })
    }

    pub(crate) fn table(&self) -> &str {
        &self.table
    }

    /// Whether the rows still belong to the table that `published` has under
    /// the recorded name. An unchanged revision proves that no session changed
    /// any schema since.
    pub(crate) fn is_current(&self, published: &Catalog, midge: &Midge) -> bool {
        !midge.truncated_since(self.definition.storage_id(), self.truncations)
            && (published.binding_revision() == self.binding_revision
                || published
                    .table_definition(&self.table)
                    .is_some_and(|(_, current)| current.accepts_rows_of(&self.definition)))
    }
}

impl CassieSession {
    /// This version's own rows of `collection`, ready to stage another one.
    pub(super) fn rows_to_stage<'a>(
        &self,
        transaction: &'a mut SessionTransactionState,
        collection: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<&'a mut CollectionChanges, CassieError> {
        let rows = staged_rows(&mut transaction.writes, collection, controls)?;
        if rows.lacks_target() && !transaction.catalog_views.is_autocommit() {
            let snapshot = transaction
                .repeatable_read
                .as_ref()
                .map(|snapshot| snapshot.truncations());
            rows.record_target(self.target_of(&transaction.catalog_views, snapshot, collection));
        }
        Ok(rows)
    }

    fn target_of(
        &self,
        views: &TransactionCatalogViews,
        snapshot_truncations: Option<u64>,
        collection: &str,
    ) -> StagedTarget {
        let Some((published, midge)) = self.publication() else {
            return StagedTarget::Private;
        };
        // The rows were read under the REPEATABLE READ snapshot, or else after
        // the statement started.
        let truncations = snapshot_truncations
            .or(views.statement_truncations())
            .unwrap_or_else(|| midge.truncation_mark());
        let catalog = views.read_committed_base().unwrap_or(&published);
        PublishedTarget::record(catalog, truncations, collection)
            .map_or(StagedTarget::Private, |target| {
                StagedTarget::Published(Arc::new(target))
            })
    }

    /// Marks the truncations committed so far.
    pub(super) fn truncation_mark(&self) -> u64 {
        self.publication()
            .map_or(0, |(_, midge)| midge.truncation_mark())
    }
}
