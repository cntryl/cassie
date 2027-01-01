use crate::types::semantic_index::{KeyedMap, KeyedSet};
use std::collections::{BTreeMap, BTreeSet};

use super::foreign_key_checks::{row_key, stored_field_types, typed_row_key, ForeignKeyReferences};
use super::foreign_key_lookup::ReferenceLookups;
use super::foreign_key_timing::KeyChecks;
use super::{Cassie, CassieSession, FieldConstraint, StatementMutationBatch, TransactionRowChange};
use cassie_runtime::CassieError;

const REFERENCE_SCAN_BATCH_SIZE: usize = 1024;

/// Values of one referenced column by their match key.
type ParentKeys = KeyedMap<crate::types::semantic::SemanticKey, Vec<serde_json::Value>>;

/// Referenced key values a transaction removes from one parent collection,
/// grouped by the child table, its column and the column it references.
/// The keys that each foreign key, by its table and its name, may lose.
type RemovedParentKeys = BTreeMap<(String, String), (FieldConstraint, ParentKeys)>;

impl Cassie {
    /// Evaluate immediate foreign keys on the final statement image. The
    /// query's read snapshot can predate every write of a modifying WITH.
    pub(crate) fn validate_statement_foreign_keys(
        &self,
        session: &CassieSession,
        batch: Option<&StatementMutationBatch>,
    ) -> Result<(), CassieError> {
        let _read = super::StatementReadScope::enter(None);
        let _overlay = super::SessionReadScope::enter(None);
        let checks = KeyChecks::Immediate;
        if let Some(batch) = batch.filter(|batch| batch.has_enclosing_transaction()) {
            // Earlier statements keep their own commit-time checks. A parent
            // another session removed must not fail an unrelated statement.
            let changed = batch.changed_row_ids()?;
            for (collection, ids) in &changed {
                self.validate_collection_foreign_keys(session, collection, checks, |id| {
                    ids.contains(id)
                })?;
            }
            for (collection, ids) in &changed {
                self.validate_selected_parent_rows(session, collection, checks, |id| {
                    ids.contains(id)
                })
                .map_err(statement_parent_error)?;
            }
            return Ok(());
        }
        self.validate_staged_keys(session, checks)
    }

    /// Checks the keys that `checks` covers for every row that `session` wrote.
    pub(super) fn validate_staged_keys(
        &self,
        session: &CassieSession,
        checks: KeyChecks<'_>,
    ) -> Result<(), CassieError> {
        let written = session.transaction_write_collections();
        for collection in &written {
            self.validate_collection_foreign_keys(session, collection, checks, |_| true)?;
        }
        for collection in &written {
            self.validate_selected_parent_rows(session, collection, checks, |_| true)
                .map_err(statement_parent_error)?;
        }
        Ok(())
    }

    fn validate_collection_foreign_keys(
        &self,
        session: &CassieSession,
        collection: &str,
        checks: KeyChecks<'_>,
        includes: impl Fn(&str) -> bool,
    ) -> Result<(), CassieError> {
        let constraints = self.catalog.get_constraints(collection);
        if constraints
            .iter()
            .all(|constraint| constraint.references_table.is_none())
        {
            return Ok(());
        }
        let mut references = ForeignKeyReferences::default();
        let schema = self.catalog.get_schema(collection);
        let snapshot = session.exact_current_write_snapshot(collection);
        for (id, change) in snapshot.ordered_changes().iter() {
            if !includes(id) {
                continue;
            }
            if let TransactionRowChange::Upsert(payload) = change {
                let payload = payload.unpack();
                let row = (Some(id.as_str()), payload.as_ref());
                let keys =
                    self.keys_to_check(Some(session), collection, &constraints, row, checks)?;
                references.collect(collection, &keys, &payload, schema.as_ref())?;
            }
        }
        self.validate_foreign_key_references(Some(session), collection, &references)
    }

    fn canonical_referential_name(&self, name: &str) -> String {
        self.catalog
            .get_schema(name)
            .map_or_else(|| name.to_string(), |schema| schema.collection)
    }

    pub(crate) fn referential_write_collections(&self, collection: &str) -> Vec<String> {
        let canonical_name = |name: &str| self.canonical_referential_name(name);
        let collection = canonical_name(collection);
        let mut collections = vec![collection.clone()];
        let mut pending = vec![collection];
        let mut visited = BTreeSet::new();
        while let Some(current) = pending.pop() {
            if !visited.insert(current.clone()) {
                continue;
            }

            for constraint in self.catalog.get_constraints(&current) {
                if let Some(referenced_table) = constraint.references_table {
                    let referenced_table = canonical_name(&referenced_table);
                    collections.push(referenced_table.clone());
                    pending.push(referenced_table);
                }
            }
            for candidate in self.catalog.referencing_tables(&current).iter() {
                if self
                    .catalog
                    .get_constraints(&candidate.name)
                    .iter()
                    .any(|constraint| {
                        constraint
                            .references_table
                            .as_deref()
                            .is_some_and(|referenced| {
                                canonical_name(referenced).eq_ignore_ascii_case(&current)
                            })
                    })
                {
                    collections.push(candidate.name.clone());
                    pending.push(candidate.name.clone());
                }
            }
        }
        collections
    }

    /// Returns the full FOREIGN KEY-connected collection set for a transaction
    /// commit, and whether any staged collection takes part in a FOREIGN KEY.
    ///
    /// `referential_write_collections` returns only the collection itself when it
    /// has no foreign keys. A self-reference also adds the collection again, so a
    /// longer list means the commit needs the referential gate.
    pub(crate) fn transaction_commit_write_gates(
        &self,
        session: &CassieSession,
    ) -> Result<(Vec<String>, bool), CassieError> {
        let mut collections = Vec::new();
        let mut referential = false;
        let schema_collections = session
            .transaction_storage_overlay()?
            .lock()
            .schema_write_collections();
        for collection in session
            .transaction_write_collections()
            .into_iter()
            .chain(schema_collections)
        {
            let linked = self.referential_write_collections(&collection);
            referential |= linked.len() > 1;
            collections.extend(linked);
        }
        Ok((collections, referential))
    }

    /// Re-checks FOREIGN KEY references for staged upserts at commit time.
    ///
    /// Statements inside an explicit transaction validate references when they
    /// stage rows, but a referenced row can be deleted by another session before
    /// COMMIT. Callers must hold the referential write gates for the staged
    /// collections so the referenced rows cannot change between this check and the
    /// commit. Each distinct referenced key is checked once per collection.
    pub(crate) fn validate_staged_foreign_keys(
        &self,
        session: &CassieSession,
    ) -> Result<(), CassieError> {
        for collection in session.transaction_write_collections() {
            self.validate_collection_foreign_keys(session, &collection, KeyChecks::All, |_| true)?;
        }
        Ok(())
    }

    /// Re-checks staged parent deletes and referenced-key updates at commit time.
    ///
    /// A statement inside an explicit transaction checks for referencing child
    /// rows when it stages a parent delete or key change, but another session can
    /// commit a new child for that key before COMMIT. Callers must hold the
    /// referential write gates so no child can be written between this check and
    /// the commit. A removed key that the transaction also restores (for example
    /// by re-inserting the parent) is not a violation.
    pub(crate) fn validate_staged_parent_references(
        &self,
        session: &CassieSession,
    ) -> Result<(), CassieError> {
        for collection in session.transaction_write_collections() {
            self.validate_staged_parent_rows(session, &collection, None)?;
        }
        Ok(())
    }

    /// The check of [`Self::validate_staged_parent_references`] for the staged
    /// rows of `collection`, or for one of them.
    pub(super) fn validate_staged_parent_rows(
        &self,
        session: &CassieSession,
        collection: &str,
        only: Option<&str>,
    ) -> Result<(), CassieError> {
        self.validate_selected_parent_rows(session, collection, KeyChecks::All, |id| {
            only.is_none_or(|only| only == id)
        })
    }

    fn validate_selected_parent_rows(
        &self,
        session: &CassieSession,
        collection: &str,
        checks: KeyChecks<'_>,
        includes: impl Fn(&str) -> bool,
    ) -> Result<(), CassieError> {
        let removed = self.removed_parent_keys(session, collection, checks, includes)?;
        if removed.is_empty() {
            return Ok(());
        }
        let remaining = self.session_parent_keys(session, collection, &removed)?;
        for ((child_table, _), (constraint, values)) in removed {
            let targets = target_columns(&constraint);
            let mut orphaned = ParentKeys::new(session.statement_execution_controls())?;
            for (key, value) in values.iter() {
                if !remaining.contains(&(targets.clone(), key.clone())) {
                    orphaned.insert(key.clone(), value.clone())?;
                }
            }
            if orphaned.is_empty() {
                continue;
            }
            if let Some(held) = self.child_reference_among(
                session,
                (&child_table, &constraint),
                (collection, &targets),
                &orphaned,
            )? {
                let targets = targets.join(", ");
                return Err(CassieError::ForeignKeyViolation {
                    detail: Some(
                        cassie_mutations::write::referential_action::referenced_key_detail(
                            &targets,
                            &held.iter().collect::<Vec<_>>(),
                            &child_table,
                        )
                        .into_boxed_str(),
                    ),
                    constraint: constraint.foreign_key_constraint_name(&child_table),
                    table: child_table,
                    column: constraint.field.clone(),
                    referenced_table: collection.into(),
                    referenced_column: targets.into(),
                });
            }
        }
        Ok(())
    }

    fn referencing_constraints(&self, collection: &str) -> Vec<(String, FieldConstraint)> {
        let mut out = Vec::new();
        for candidate in self.catalog.referencing_tables(collection).iter() {
            for constraint in self.catalog.get_constraints(&candidate.name) {
                let references_collection =
                    constraint
                        .references_table
                        .as_deref()
                        .is_some_and(|referenced| {
                            self.canonical_referential_name(referenced)
                                .eq_ignore_ascii_case(collection)
                        });
                if references_collection && constraint.references_field.is_some() {
                    out.push((candidate.name.clone(), constraint));
                }
            }
        }
        out
    }

    /// Collects the committed referenced-key values that staged deletes and
    /// key-changing updates remove from `collection`.
    fn removed_parent_keys(
        &self,
        session: &CassieSession,
        collection: &str,
        checks: KeyChecks<'_>,
        includes: impl Fn(&str) -> bool,
    ) -> Result<RemovedParentKeys, CassieError> {
        let mut referencing = self.referencing_constraints(collection);
        referencing.retain(|(child, constraint)| checks.cover(Some(session), child, constraint));
        let schema = self.catalog.get_schema(collection);
        let mut removed = RemovedParentKeys::new();
        if referencing.is_empty() {
            return Ok(removed);
        }
        let snapshot = session.exact_current_write_snapshot(collection);
        for (row_id, change) in snapshot.ordered_changes().iter() {
            if !includes(row_id) {
                continue;
            }
            let Some(committed) = self.midge.get_document(collection, row_id)? else {
                continue;
            };
            for (child_table, constraint) in &referencing {
                let targets = target_columns(constraint);
                let old_values = targets
                    .iter()
                    .map(|column| {
                        let value = committed.payload.get(column);
                        value.filter(|_| {
                            !super::field_value_is_sql_null(value, schema.as_ref(), column)
                        })
                    })
                    .collect::<Option<Vec<_>>>();
                let (Some(old_values), Some(old_key)) = (
                    old_values,
                    row_key(schema.as_ref(), &targets, &committed.payload)?,
                ) else {
                    continue;
                };
                let key_removed = match change {
                    TransactionRowChange::Delete => true,
                    TransactionRowChange::Upsert(payload) => {
                        row_key(schema.as_ref(), &targets, &payload.unpack())?.as_ref()
                            != Some(&old_key)
                    }
                };
                if key_removed {
                    let entry = removed.entry((
                        child_table.clone(),
                        constraint.foreign_key_constraint_name(child_table),
                    ));
                    let values = match entry {
                        std::collections::btree_map::Entry::Occupied(entry) => {
                            &mut entry.into_mut().1
                        }
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            &mut entry
                                .insert((
                                    constraint.clone(),
                                    ParentKeys::new(session.statement_execution_controls())?,
                                ))
                                .1
                        }
                    };
                    values.insert(old_key, old_values.into_iter().cloned().collect())?;
                }
            }
        }
        Ok(removed)
    }

    fn session_parent_keys(
        &self,
        session: &CassieSession,
        collection: &str,
        removed: &RemovedParentKeys,
    ) -> Result<KeyedSet<(Vec<String>, crate::types::semantic::SemanticKey)>, CassieError> {
        let mut remaining = KeyedSet::new(session.statement_execution_controls())?;
        let schema = self.catalog.get_schema(collection);
        let mut lookups = ReferenceLookups::new(self, Some(session));
        let mut scanned = BTreeSet::new();
        for (constraint, values) in removed.values() {
            let columns = target_columns(constraint);
            for (key, value) in values.iter() {
                match lookups.holds(collection, &columns, value)? {
                    Some(true) => {
                        remaining.insert((columns.clone(), key.clone()))?;
                    }
                    Some(false) => {}
                    None => {
                        scanned.insert(columns.clone());
                        break;
                    }
                }
            }
        }
        if scanned.is_empty() {
            return Ok(remaining);
        }
        let batches = self.scan_documents_batched_for_session(
            Some(session),
            collection,
            REFERENCE_SCAN_BATCH_SIZE,
        )?;
        for document in batches.into_iter().flatten() {
            for columns in &scanned {
                if let Some(key) = row_key(schema.as_ref(), columns, &document.payload)? {
                    remaining.insert((columns.clone(), key))?;
                }
            }
        }
        Ok(remaining)
    }

    fn child_reference_among(
        &self,
        session: &CassieSession,
        (child_table, constraint): (&str, &FieldConstraint),
        (parent, targets): (&str, &[String]),
        values: &ParentKeys,
    ) -> Result<Option<Vec<serde_json::Value>>, CassieError> {
        let parent_types = stored_field_types(&self.catalog, parent, targets);
        let child_fields = constraint
            .foreign_key_columns()
            .into_iter()
            .map(|(field, _)| field)
            .collect::<Vec<_>>();
        let references =
            |payload: &serde_json::Value| -> Result<Option<Vec<serde_json::Value>>, CassieError> {
                let key = typed_row_key(&parent_types, &child_fields, payload)?;
                Ok(key.and_then(|key| values.get(&key).cloned()))
            };
        // The storage overlay hides every committed row of a truncated
        // relation. Only writes made after the truncate can still reference us.
        if self
            .catalog
            .collection_storage_id(child_table)
            .is_some_and(|id| session.has_truncated(id))
        {
            let staged = session.exact_current_write_snapshot(child_table);
            for change in staged.ordered_changes().values() {
                if let TransactionRowChange::Upsert(payload) = change {
                    if let Some(value) = references(&payload.unpack())? {
                        return Ok(Some(value));
                    }
                }
            }
            return Ok(None);
        }
        match crate::executor::index_finds_reference(
            self,
            session,
            (child_table, &child_fields),
            &parent_types,
            values.iter(),
        )? {
            crate::executor::IndexedReference::NoIndex => {}
            crate::executor::IndexedReference::Missing => return Ok(None),
            crate::executor::IndexedReference::Held(value) => return Ok(Some(value)),
        }
        let batches = self.scan_documents_batched_for_session(
            Some(session),
            child_table,
            REFERENCE_SCAN_BATCH_SIZE,
        )?;
        for document in batches.into_iter().flatten() {
            if let Some(value) = references(&document.payload)? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }
}

/// The columns that a foreign key refers to.
fn target_columns(constraint: &FieldConstraint) -> Vec<String> {
    constraint
        .foreign_key_columns()
        .into_iter()
        .map(|(_, target)| target.to_owned())
        .collect()
}

fn statement_parent_error(error: CassieError) -> CassieError {
    let CassieError::ForeignKeyViolation {
        constraint,
        table,
        referenced_table,
        referenced_column,
        detail,
        ..
    } = error
    else {
        return error;
    };
    let mut diagnostic = cassie_runtime::DiagnosticError::new(
        "23503",
        cassie_mutations::write::referential_action::referenced_row_message(
            &constraint,
            &table,
            &referenced_table,
            &referenced_column,
        ),
    )
    .with_constraint(table, constraint);
    diagnostic.detail = detail.map(String::from);
    diagnostic.into()
}
