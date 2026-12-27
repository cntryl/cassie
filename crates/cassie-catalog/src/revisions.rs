//! Revision counters and derived metadata owned by one catalog view.
//!
//! Each owner keeps a memo for its catalog maps alone, so detached snapshots
//! that differ under the same binding revision cannot read one another's
//! derived entries. A lookup reads the binding revision before deriving and
//! does not hold the memo lock while the derive closure runs. If the catalog
//! changes after this derivation read, the result remains associated only with
//! the older revision, which no later lookup requests.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use cassie_sql::catalog_declarations::IndexMeta;

mod derived_memo;
use crate::catalog::metadata::ReferenceDirectory;
use derived_memo::DerivedMemo;
pub(crate) use derived_memo::{MaterializedNames, PgCatalogNames};

#[cfg(test)]
mod tests;

/// Binding and publication revisions for a catalog view, with derived metadata
/// memoized only within that view.
#[derive(Debug, Default)]
pub struct CatalogRevisions {
    version: AtomicU64,
    bindings: AtomicU64,
    derived: DerivedMemo,
}

impl CatalogRevisions {
    pub(crate) fn references(
        &self,
        derive: impl FnOnce() -> ReferenceDirectory,
    ) -> Arc<ReferenceDirectory> {
        self.derived.references(self.binding_revision(), derive)
    }

    pub(crate) fn materialized(
        &self,
        derive: impl FnOnce() -> MaterializedNames,
    ) -> Arc<MaterializedNames> {
        self.derived.materialized(self.binding_revision(), derive)
    }

    pub(crate) fn pg_catalog_names(
        &self,
        derive: impl FnOnce() -> PgCatalogNames,
    ) -> Arc<PgCatalogNames> {
        self.derived
            .pg_catalog_names(self.binding_revision(), derive)
    }

    pub(crate) fn raw_indexes(
        &self,
        relation: &str,
        derive: impl FnOnce() -> Vec<IndexMeta>,
    ) -> Arc<[IndexMeta]> {
        self.derived
            .raw_indexes(self.binding_revision(), relation, derive)
    }

    fn new(version: u64, bindings: u64) -> Self {
        Self {
            version: AtomicU64::new(version),
            bindings: AtomicU64::new(bindings),
            derived: DerivedMemo::default(),
        }
    }

    /// Returns the current publication revision.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// Returns the current revision used to key derived catalog metadata.
    #[must_use]
    pub fn binding_revision(&self) -> u64 {
        self.bindings.load(Ordering::SeqCst)
    }

    /// Advances both the binding and publication revisions.
    pub fn bump_catalog_revision(&self) {
        self.bindings.fetch_add(1, Ordering::SeqCst);
        self.bump_maintenance_revision();
    }

    /// Advances the publication revision without invalidating derived metadata.
    pub fn bump_maintenance_revision(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    /// Creates an independent revision owner at `version`, using this owner's
    /// current binding revision and a fresh derived metadata memo.
    #[must_use]
    pub fn detached_at(&self, version: u64) -> Self {
        Self::new(version, self.binding_revision())
    }

    /// Returns query indexes derived for `relation` at this owner's current
    /// binding revision.
    pub fn query_indexes(
        &self,
        relation: &str,
        derive: impl FnOnce() -> Vec<IndexMeta>,
    ) -> Arc<[IndexMeta]> {
        let revision = self.binding_revision();
        self.derived.query_indexes(revision, relation, derive)
    }

    /// Returns NOT NULL and primary-key fields derived for `relation` at this
    /// owner's current binding revision.
    pub fn not_null_fields(
        &self,
        relation: &str,
        derive: impl FnOnce() -> BTreeSet<String>,
    ) -> Arc<BTreeSet<String>> {
        let revision = self.binding_revision();
        self.derived.not_null_fields(revision, relation, derive)
    }
}
