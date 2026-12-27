//! Per-revision memo of metadata derived from one catalog view.

use crate::catalog::metadata::ReferenceDirectory;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use cassie_sql::catalog_declarations::IndexMeta;
use parking_lot::RwLock;

/// Relations remembered per revision; lookups past this derive without
/// storing, so names that resolve to nothing cannot grow the memo.
const MAX_RELATIONS: usize = 1_024;

type QueryIndexes = Arc<[IndexMeta]>;
type NotNullFields = Arc<BTreeSet<String>>;
pub(crate) type PgCatalogNames = HashSet<[String; 2]>;

/// Only binding data belongs here. A stale mark can change a projection's
/// status without changing its definition or output ownership.
#[derive(Debug, Default)]
pub(crate) struct MaterializedNames {
    pub(crate) names: Vec<String>,
    pub(crate) outputs: HashMap<String, String>,
}

#[derive(Debug, Default)]
pub(super) struct DerivedMemo {
    entries: RwLock<Entries>,
}

#[derive(Debug, Default)]
struct Entries {
    revision: u64,
    references: Option<Arc<ReferenceDirectory>>,
    materialized: Option<Arc<MaterializedNames>>,
    pg_catalog_names: Option<Arc<PgCatalogNames>>,
    raw_indexes: HashMap<String, QueryIndexes>,
    query_indexes: HashMap<String, QueryIndexes>,
    not_null_fields: HashMap<String, NotNullFields>,
}

impl Entries {
    fn reset_to(&mut self, revision: u64) {
        self.revision = revision;
        self.references = None;
        self.materialized = None;
        self.pg_catalog_names = None;
        self.raw_indexes.clear();
        self.query_indexes.clear();
        self.not_null_fields.clear();
    }
}

impl DerivedMemo {
    pub(super) fn references(
        &self,
        revision: u64,
        derive: impl FnOnce() -> ReferenceDirectory,
    ) -> Arc<ReferenceDirectory> {
        self.directory(
            revision,
            |entries| &entries.references,
            |entries| &mut entries.references,
            derive,
        )
    }

    pub(super) fn materialized(
        &self,
        revision: u64,
        derive: impl FnOnce() -> MaterializedNames,
    ) -> Arc<MaterializedNames> {
        self.directory(
            revision,
            |entries| &entries.materialized,
            |entries| &mut entries.materialized,
            derive,
        )
    }

    pub(super) fn pg_catalog_names(
        &self,
        revision: u64,
        derive: impl FnOnce() -> PgCatalogNames,
    ) -> Arc<PgCatalogNames> {
        self.directory(
            revision,
            |entries| &entries.pg_catalog_names,
            |entries| &mut entries.pg_catalog_names,
            derive,
        )
    }

    fn directory<T>(
        &self,
        revision: u64,
        get: impl Fn(&Entries) -> &Option<Arc<T>>,
        set: impl Fn(&mut Entries) -> &mut Option<Arc<T>>,
        derive: impl FnOnce() -> T,
    ) -> Arc<T> {
        {
            let entries = self.entries.read();
            if entries.revision == revision {
                if let Some(found) = get(&entries) {
                    return Arc::clone(found);
                }
            }
        }
        let derived = Arc::new(derive());
        let mut entries = self.entries.write();
        if entries.revision < revision {
            entries.reset_to(revision);
        }
        if entries.revision == revision {
            *set(&mut entries) = Some(Arc::clone(&derived));
        }
        derived
    }

    pub(super) fn raw_indexes(
        &self,
        revision: u64,
        relation: &str,
        derive: impl FnOnce() -> Vec<IndexMeta>,
    ) -> QueryIndexes {
        self.memoized(
            revision,
            relation,
            |entries| &entries.raw_indexes,
            |entries| &mut entries.raw_indexes,
            || derive().into(),
        )
    }

    pub(super) fn query_indexes(
        &self,
        revision: u64,
        relation: &str,
        derive: impl FnOnce() -> Vec<IndexMeta>,
    ) -> QueryIndexes {
        self.memoized(
            revision,
            relation,
            |entries| &entries.query_indexes,
            |entries| &mut entries.query_indexes,
            || derive().into(),
        )
    }

    pub(super) fn not_null_fields(
        &self,
        revision: u64,
        relation: &str,
        derive: impl FnOnce() -> BTreeSet<String>,
    ) -> NotNullFields {
        self.memoized(
            revision,
            relation,
            |entries| &entries.not_null_fields,
            |entries| &mut entries.not_null_fields,
            || Arc::new(derive()),
        )
    }

    fn memoized<T: ?Sized>(
        &self,
        revision: u64,
        relation: &str,
        map: impl Fn(&Entries) -> &HashMap<String, Arc<T>>,
        map_mut: impl Fn(&mut Entries) -> &mut HashMap<String, Arc<T>>,
        derive: impl FnOnce() -> Arc<T>,
    ) -> Arc<T> {
        {
            let entries = self.entries.read();
            if entries.revision == revision {
                if let Some(found) = map(&entries).get(relation) {
                    return Arc::clone(found);
                }
            }
        }
        let derived = derive();
        let mut entries = self.entries.write();
        if entries.revision < revision {
            entries.reset_to(revision);
        }
        // A newer revision already in the memo means the catalog changed
        // after this derivation read.
        if entries.revision == revision {
            let stored = map_mut(&mut entries);
            if stored.len() < MAX_RELATIONS {
                stored.insert(relation.to_owned(), Arc::clone(&derived));
            }
        }
        derived
    }
}
