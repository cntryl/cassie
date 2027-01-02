//! Publication of a schema change over committed row writes of other tables.
//!
//! A committed write moves the cardinality and the maintenance state of its
//! table. Neither is a definition, so a pending schema change keeps its
//! meaning unless it depends on the rows or on the records of that table.
//! New statistics of a table move no row, so they never conflict.

use std::collections::{BTreeSet, HashMap};

use cassie_core::catalog::scope::DatabaseMeta;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_core::request::accounted::json::JSON_MAP_ENTRY_BYTES;
use cassie_sql::catalog_declarations::ProjectionMeta;
use cassie_sql::declarations::FieldConstraint;

use super::rebase::{publication_guards, visit_changed};
use super::CatalogReadGuards;
use crate::snapshot::{
    matches_map, name_may_belong_to, sequence_definition_exact_eq, ExactMetadataEq,
    SnapshotControls, SnapshotReservation,
};
use crate::state::CatalogState;

/// Reports whether the live catalog moved only by new statistics, or by row
/// writes of tables that the pending schema change does not depend on.
///
/// A change that holds data computed from rows, as that of `REINDEX`, is not
/// `row_independent` and allows only new statistics. The commit itself checks staged rows, their foreign keys and the
/// tables of a pending `TRUNCATE`, under the write gates it holds here.
///
/// # Errors
/// Returns the caller's interruption or accounting error.
#[doc(hidden)]
pub fn can_rebase_over_row_writes<A, C>(
    live_state: &CatalogState<A>,
    base_state: &CatalogState<A>,
    staged_state: &CatalogState<A>,
    owner: &DatabaseMeta,
    row_independent: bool,
    controls: &C,
) -> Result<bool, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    let (live, base, staged) = publication_guards(live_state, base_state, staged_state, controls)?;
    let mut written = WrittenTables::<C> {
        names: BTreeSet::new(),
        refreshed_sources: false,
        memory: controls.reserve(0)?,
    };
    if !base.collect_row_writes(&live, &staged, owner, controls, &mut written)? {
        return Ok(false);
    }
    if written.names.is_empty() && !written.refreshed_sources {
        return Ok(true);
    }
    Ok(row_independent
        && base.keeps_records_of(&staged, owner, &written.names, controls)?
        && base.keeps_types_and_projections(&staged, owner, &written.names, controls)?
        && base.keeps_references_of(&staged, owner, &written.names, controls)?
        && staged.new_index_identities_are_free(&base, &live, &owner.name, controls)?)
}

struct WrittenTables<C: SnapshotControls> {
    names: BTreeSet<String>,
    /// Whether rows of a view that the change refreshes were written.
    refreshed_sources: bool,
    memory: C::Reservation,
}

impl<C: SnapshotControls> WrittenTables<C> {
    fn insert(&mut self, name: &str) -> Result<(), C::Error> {
        if !self.names.contains(name) {
            self.memory
                .try_grow(JSON_MAP_ENTRY_BYTES.saturating_add(name.len()))?;
            self.names.insert(name.to_owned());
        }
        Ok(())
    }
}

impl<A: Clone> CatalogReadGuards<'_, A> {
    /// Collects the written tables, or returns `false` when `live` holds any
    /// other change.
    fn collect_row_writes<C>(
        &self,
        live: &Self,
        staged: &Self,
        owner: &DatabaseMeta,
        controls: &C,
        written: &mut WrittenTables<C>,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let database = owner.name.as_str();
        let relation = |name: &str| name_may_belong_to(name, database, false);
        macro_rules! unchanged {
            ($field:ident, $include:expr) => {
                unchanged!($field, $include, ExactMetadataEq::exact_eq);
            };
            ($field:ident, $include:expr, $equal:path) => {
                if !matches_map(&self.$field, &live.$field, $include, $equal, controls)? {
                    return Ok(false);
                }
            };
        }
        if !self.matches_untracked_dependencies(live, owner, controls)? {
            return Ok(false);
        }
        unchanged!(collections, |key, _| relation(key));
        unchanged!(schemas, |key, _| relation(key));
        unchanged!(constraints, |key, _| relation(key));
        unchanged!(indexes, |_, value| relation(&value.collection));
        unchanged!(namespaces, |key, _| name_may_belong_to(key, database, true));
        unchanged!(
            sequences,
            |key, _| relation(key),
            sequence_definition_exact_eq
        );
        unchanged!(object_comments, |_, value| value
            .address
            .database
            .eq_ignore_ascii_case(database));
        Ok(visit_changed(
            &self.cardinality,
            &live.cardinality,
            |key, _| relation(key),
            ExactMetadataEq::exact_eq,
            controls,
            |key, _| {
                let (before, after) = (self.cardinality.get(key), live.cardinality.get(key));
                if !is_recount(before, after) {
                    written.insert(key)?;
                }
                Ok(self.collections.contains_key(key))
            },
        )? && visit_changed(
            &self.projections,
            &live.projections,
            |key, _| relation(key),
            ExactMetadataEq::exact_eq,
            controls,
            |key, _| {
                if self.is_hash_repair(live, key, controls)? {
                    return Ok(true);
                }
                if self.is_refresh_beside_stale_marks(live, staged, key, controls)? {
                    written.refreshed_sources = true;
                    return Ok(true);
                }
                written.insert(key)?;
                self.projection_maintenance(live, key, controls)
            },
        )?)
    }

    /// Whether the record of the table moved only in its hashes. The commit
    /// carries them over to a staged record, and compares the rows that the
    /// change read with the stored ones itself.
    fn is_hash_repair<C>(&self, live: &Self, key: &str, controls: &C) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let (Some(before), Some(after)) = (self.projections.get(key), live.projections.get(key))
        else {
            return Ok(false);
        };
        if before.materialized.is_some() {
            return Ok(false);
        }
        let mut repaired = before.clone();
        repaired.hashes = after.hashes.clone();
        repaired.exact_eq(after, controls)
    }

    /// Whether the pending change refreshes a materialized view whose live
    /// record moved only because its sources were written. The commit carries
    /// the stale marks over to the refreshed record.
    fn is_refresh_beside_stale_marks<C>(
        &self,
        live: &Self,
        staged: &Self,
        key: &str,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let (Some(before), Some(after)) = (self.projections.get(key), live.projections.get(key))
        else {
            return Ok(false);
        };
        if !before.is_sql_materialized_view() || !is_view(staged.projections.get(key)) {
            return Ok(false);
        }
        let mut marked = before.clone();
        marked.mark_stale(after.lag.saturating_sub(before.lag));
        marked.exact_eq(after, controls)
    }

    /// Whether the pending change leaves every record of the written tables.
    fn keeps_records_of<C>(
        &self,
        staged: &Self,
        owner: &DatabaseMeta,
        written: &BTreeSet<String>,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        macro_rules! same_record {
            ($($field:ident),*) => {
                $(for name in written {
                    if !same_entry(&self.$field, &staged.$field, name, controls)? {
                        return Ok(false);
                    }
                })*
            };
        }
        same_record!(collections, schemas, constraints, projections, cardinality);
        macro_rules! unchanged_indexes {
            ($($field:ident),*) => {
                $(if !matches_map(
                    &self.$field,
                    &staged.$field,
                    |_, value| written.contains(&value.collection),
                    ExactMetadataEq::exact_eq,
                    controls,
                )? {
                    return Ok(false);
                })*
            };
        }
        unchanged_indexes!(indexes, vector_indexes);
        // A default can draw from any sequence. Only a new one, or one that
        // another table owns, cannot serve the written tables.
        visit_changed(
            &self.sequences,
            &staged.sequences,
            |key, _| name_may_belong_to(key, &owner.name, false),
            sequence_definition_exact_eq,
            controls,
            |key, sequence| {
                Ok(!self.sequences.contains_key(key)
                    || sequence
                        .owned_by
                        .as_ref()
                        .is_some_and(|owned| !written.contains(&owned.table)))
            },
        )
    }

    /// Whether the pending change leaves the types that written rows may use,
    /// and adds nothing that is computed from written rows and kept.
    fn keeps_types_and_projections<C>(
        &self,
        staged: &Self,
        owner: &DatabaseMeta,
        written: &BTreeSet<String>,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let relation = |name: &str| name_may_belong_to(name, &owner.name, false);
        macro_rules! only_new {
            ($($field:ident),*) => {
                $(if !visit_changed(
                    &self.$field,
                    &staged.$field,
                    |_, value| relation(&value.name),
                    ExactMetadataEq::exact_eq,
                    controls,
                    |key, _| Ok(!self.$field.contains_key(key)),
                )? {
                    return Ok(false);
                })*
            };
        }
        macro_rules! unchanged {
            ($($field:ident),*) => {
                $(if !matches_map(
                    &self.$field,
                    &staged.$field,
                    |_, value| relation(&value.name),
                    ExactMetadataEq::exact_eq,
                    controls,
                )? {
                    return Ok(false);
                })*
            };
        }
        only_new!(domain_types, composite_types, enum_types);
        unchanged!(rollups, retention_policies, property_graphs);
        visit_changed(
            &self.projections,
            &staged.projections,
            |key, _| relation(key),
            ExactMetadataEq::exact_eq,
            controls,
            |key, _| {
                let after = staged.projections.get(key);
                Ok(after
                    .and_then(|projection| projection.materialized.as_ref())
                    .is_none_or(|materialized| {
                        // The commit marks a new view stale when a source has moved
                        // past the generation that it was built from.
                        let knows_sources = || {
                            materialized.source_collections.iter().all(|source| {
                                !written.contains(source)
                                    || after.is_some_and(|view| reads_generation_of(view, source))
                            })
                        };
                        is_view(after) && (is_view(self.projections.get(key)) || knows_sources())
                    }))
            },
        )
    }

    /// Whether foreign keys between a changed and a written table still say
    /// what the writer and the schema change each checked.
    fn keeps_references_of<C>(
        &self,
        staged: &Self,
        owner: &DatabaseMeta,
        written: &BTreeSet<String>,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        // A new reference was validated against rows that have changed since.
        for (name, constraints) in &*staged.constraints {
            controls.check_interruption()?;
            if !name_may_belong_to(name, &owner.name, false) {
                continue;
            }
            for constraint in constraints {
                if constraint
                    .references_table
                    .as_ref()
                    .is_some_and(|target| written.contains(target))
                    && !contains_exact(self.constraints.get(name), constraint, controls)?
                {
                    return Ok(false);
                }
            }
        }
        // A written child compared its key with the parent's key as it was.
        for constraint in written
            .iter()
            .filter_map(|name| self.constraints.get(name))
            .flatten()
        {
            controls.check_interruption()?;
            let Some(parent) = &constraint.references_table else {
                continue;
            };
            if !self.keeps_referenced_key(staged, parent, constraint, controls)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn keeps_referenced_key<C>(
        &self,
        staged: &Self,
        parent: &str,
        constraint: &FieldConstraint<A>,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let (Some(before), Some(after)) = (self.schemas.get(parent), staged.schemas.get(parent))
        else {
            return Ok(false);
        };
        let columns = constraint.foreign_key_columns();
        if columns.is_empty() {
            return before.exact_eq(after, controls);
        }
        for (_, field) in columns {
            let key = |schema: &crate::CollectionSchema| {
                schema
                    .fields
                    .iter()
                    .find(|candidate| candidate.name == field)
                    .cloned()
            };
            let same = match (key(before), key(after)) {
                (Some(before), Some(after)) => before.exact_eq(&after, controls)?,
                _ => false,
            };
            if !same {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Whether the record is that of a materialized view, which holds its query as
/// of the last refresh and so needs no row written since.
fn is_view(projection: Option<&ProjectionMeta>) -> bool {
    projection.is_some_and(ProjectionMeta::is_sql_materialized_view)
}

/// Whether the rows of the view tell which generation of `source` they show.
fn reads_generation_of(view: &ProjectionMeta, source: &str) -> bool {
    view.versions
        .iter()
        .filter(|version| Some(&version.version_id) == view.active_version.as_ref())
        .filter_map(|version| version.source_generations.as_ref())
        .any(|sources| sources.contains_key(source))
}

/// Whether the statistics of a table were only counted anew. A write moves the
/// number of rows, and never makes statistics for a table that had none.
fn is_recount(
    before: Option<&CollectionCardinalityStats>,
    after: Option<&CollectionCardinalityStats>,
) -> bool {
    after.is_some_and(|after| {
        after.hydrated
            && before.is_none_or(|before| {
                before.row_count == after.row_count
                    && before.row_count_carry == after.row_count_carry
            })
    })
}

fn same_entry<V, C>(
    before: &HashMap<String, V>,
    after: &HashMap<String, V>,
    name: &str,
    controls: &C,
) -> Result<bool, C::Error>
where
    V: ExactMetadataEq<C>,
    C: SnapshotControls,
{
    match (before.get(name), after.get(name)) {
        (Some(before), Some(after)) => before.exact_eq(after, controls),
        (None, None) => Ok(true),
        _ => Ok(false),
    }
}

fn contains_exact<V, C>(values: Option<&Vec<V>>, wanted: &V, controls: &C) -> Result<bool, C::Error>
where
    V: ExactMetadataEq<C>,
    C: SnapshotControls,
{
    for value in values.into_iter().flatten() {
        if value.exact_eq(wanted, controls)? {
            return Ok(true);
        }
    }
    Ok(false)
}
