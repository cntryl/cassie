//! Per-revision memo of metadata derived from one catalog view.

use crate::catalog::metadata::ReferenceDirectory;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use cassie_sql::catalog_declarations::IndexMeta;
use parking_lot::RwLock;

/// Relations remembered per revision; lookups past this derive without
/// storing, so names that resolve to nothing cannot grow the memo.
const MAX_RELATIONS: usize = 1_024;

type QueryIndexes = Arc<[IndexMeta]>;
type NotNullFields = Arc<BTreeSet<String>>;

#[derive(Debug, Default)]
pub(super) struct DerivedMemo {
    entries: RwLock<Entries>,
}

#[derive(Debug, Default)]
struct Entries {
    revision: u64,
    references: Option<Arc<ReferenceDirectory>>,
    query_indexes: HashMap<String, QueryIndexes>,
    not_null_fields: HashMap<String, NotNullFields>,
}

impl Entries {
    fn reset_to(&mut self, revision: u64) {
        self.revision = revision;
        self.references = None;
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
        {
            let entries = self.entries.read();
            if entries.revision == revision {
                if let Some(found) = &entries.references {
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
            entries.references = Some(Arc::clone(&derived));
        }
        derived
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
