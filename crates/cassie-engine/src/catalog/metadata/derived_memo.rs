//! Per-revision memo of metadata the planner and executor derive from the
//! catalog maps on every statement: each relation's query indexes and its
//! NOT NULL fields.
//!
//! Each [`CatalogRevisions`](super::CatalogRevisions) instance owns one memo,
//! so a detached or forked catalog, whose maps can differ under the same
//! binding revision number, never reads another catalog's entries. Every
//! writer of the maps these derivations read bumps the binding revision, and
//! a lookup reads the revision before deriving: a concurrent change leaves
//! the result under the older revision, which no later lookup asks for.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use parking_lot::RwLock;

use crate::catalog::IndexMeta;

/// Relations remembered per revision; lookups past this derive without
/// storing, so names that resolve to nothing cannot grow the memo.
const MAX_RELATIONS: usize = 1_024;

pub(super) type QueryIndexes = Arc<[IndexMeta]>;
pub(super) type NotNullFields = Arc<BTreeSet<String>>;

#[derive(Debug, Default)]
pub(super) struct DerivedMemo {
    entries: RwLock<Entries>,
}

#[derive(Debug, Default)]
struct Entries {
    revision: u64,
    query_indexes: HashMap<String, QueryIndexes>,
    not_null_fields: HashMap<String, NotNullFields>,
}

impl Entries {
    fn reset_to(&mut self, revision: u64) {
        self.revision = revision;
        self.query_indexes.clear();
        self.not_null_fields.clear();
    }
}

impl DerivedMemo {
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
            || {
                record_derivation();
                derive().into()
            },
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
            || {
                record_derivation();
                Arc::new(derive())
            },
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
        // after this derivation read it.
        if entries.revision == revision {
            let stored = map_mut(&mut entries);
            if stored.len() < MAX_RELATIONS {
                stored.insert(relation.to_owned(), Arc::clone(&derived));
            }
        }
        derived
    }
}

#[cfg(test)]
thread_local! {
    static DERIVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn derivations() -> usize {
    DERIVATIONS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_derivation() {
    DERIVATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
const fn record_derivation() {}

#[cfg(test)]
#[path = "derived_memo_tests.rs"]
mod tests;
