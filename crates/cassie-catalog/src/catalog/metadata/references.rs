//! Only child tables that actually declare a reference take part in a parent
//! write. This directory is local to one catalog owner's binding revision.

use std::collections::HashMap;
use std::sync::Arc;

use super::{name_matches, Catalog, CollectionMeta, FieldConstraint};

thread_local! {
    // A synchronous statement can inspect more than one catalog (its private
    // view and the published one). Count actual list access on that worker.
    static CONSTRAINT_LIST_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[doc(hidden)]
#[must_use]
pub fn constraint_list_reads() -> usize {
    CONSTRAINT_LIST_READS.with(std::cell::Cell::get)
}

pub(in crate::catalog) fn record_constraint_list_read() {
    CONSTRAINT_LIST_READS.with(|count| count.set(count.get().saturating_add(1)));
}

#[derive(Debug, Default)]
pub(crate) struct ReferenceDirectory {
    children: HashMap<String, Arc<[CollectionMeta]>>,
}

impl Catalog {
    #[must_use]
    pub fn get_constraints(&self, collection: &str) -> Vec<FieldConstraint> {
        record_constraint_list_read();
        let constraints = self.state.objects().constraints.read();
        constraints
            .get(collection)
            .cloned()
            .or_else(|| {
                constraints
                    .iter()
                    .find(|(stored, _)| name_matches(stored, collection))
                    .map(|(_, value)| value.clone())
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn get_constraint(&self, collection: &str, field: &str) -> Option<FieldConstraint> {
        record_constraint_list_read();
        self.state
            .objects()
            .constraints
            .read()
            .get(collection)
            .and_then(|constraints| {
                constraints
                    .iter()
                    .find(|constraint| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::reference_matches_stored(
                            field,
                            &constraint.field,
                        )
                    })
                    .cloned()
            })
    }

    /// Candidate child tables, in the same order as the full catalog walk.
    /// A parent can be stored as a canonical name or named by an alias. Keep
    /// both spellings so callers can apply their original exact checks.
    #[must_use]
    pub fn referencing_tables(&self, parent: &str) -> Arc<[CollectionMeta]> {
        let directory = self
            .state
            .revisions()
            .references(|| self.reference_directory());
        directory
            .children
            .get(&parent.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    fn reference_directory(&self) -> ReferenceDirectory {
        // Do not take another catalog lock while holding the constraints map.
        // Only copy the names of actual foreign keys.
        let edges = {
            let constraints = self.state.objects().constraints.read();
            constraints
                .iter()
                .flat_map(|(child, fields)| {
                    fields.iter().filter_map(move |field| {
                        field
                            .references_table
                            .as_ref()
                            .map(|parent| (child.clone(), parent.clone()))
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut children: HashMap<String, Vec<CollectionMeta>> = HashMap::new();
        for (child, parent) in edges {
            let Some(collection) = self.get_collection(&child) else {
                continue;
            };
            let raw = parent.to_ascii_lowercase();
            if let Some(schema) = self.get_schema(&parent) {
                let canonical = schema.collection.to_ascii_lowercase();
                if canonical != raw {
                    children
                        .entry(canonical)
                        .or_default()
                        .push(collection.clone());
                }
            }
            children.entry(raw).or_default().push(collection);
        }
        let children = children
            .into_iter()
            .map(|(parent, mut tables)| {
                tables.sort_by_key(|table| table.name.to_ascii_lowercase());
                tables.dedup_by(|a, b| a.name == b.name);
                (parent, tables.into())
            })
            .collect();
        ReferenceDirectory { children }
    }
}
