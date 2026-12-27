//! Runs the referential actions of an update after its rows are written.

use std::collections::BTreeSet;
use std::mem::size_of;

use cassie_runtime::accounted::json::retained_bytes;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;
use cassie_storage::adapter::DocumentRef;

use super::super::{check_timeout, QueryError};
use super::ReferentialScope;

/// The referenced keys that a statement has changed so far.
///
/// As in `PostgreSQL`, their actions run when all rows of the statement are
/// written. A row that references a changed key can be one of them. The action
/// then changes its new version, which no later write of the statement replaces.
#[derive(Default)]
pub(in crate::executor::execution) struct KeyChanges {
    changes: Vec<KeyChange>,
    memory: Option<QueryMemoryReservation>,
}

/// The referenced columns of one row that got another value.
struct KeyChange {
    before: serde_json::Value,
    after: serde_json::Value,
}

impl KeyChanges {
    /// Writes a row of the statement and keeps the keys that it changes.
    pub(in crate::executor::execution) fn update_row(
        &mut self,
        scope: &ReferentialScope<'_>,
        table: &str,
        row_id: &str,
        before: &serde_json::Value,
        after: serde_json::Value,
    ) -> Result<DocumentRef, QueryError> {
        check_timeout(scope.controls)?;
        super::preflight_collections(scope, BTreeSet::from([table.to_string()]))?;
        let document = super::write_updated_row(scope, table, row_id, after)?;
        self.keep(scope, table, before, &document.payload)?;
        Ok(document)
    }

    fn keep(
        &mut self,
        scope: &ReferentialScope<'_>,
        table: &str,
        before: &serde_json::Value,
        after: &serde_json::Value,
    ) -> Result<(), QueryError> {
        let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
            return Ok(());
        };
        let mut old = serde_json::Map::new();
        let mut new = serde_json::Map::new();
        for (_, constraint) in super::referencing_constraints(scope, table)? {
            if !super::changes_key(&constraint, before, after) {
                continue;
            }
            // A column that stays is still part of the key that changes.
            for (_, field) in constraint.foreign_key_columns() {
                if let Some(value) = before.get(field) {
                    old.insert(field.to_owned(), value.clone());
                }
                if let Some(value) = after.get(field) {
                    new.insert(field.to_owned(), value.clone());
                }
            }
        }
        // Nothing references a key that was not there before.
        if old.is_empty() {
            return Ok(());
        }
        let change = KeyChange {
            before: serde_json::Value::Object(old),
            after: serde_json::Value::Object(new),
        };
        let bytes = add(
            size_of::<KeyChange>(),
            add(
                retained_bytes(&change.before)?,
                retained_bytes(&change.after)?,
            )?,
        )?;
        match &mut self.memory {
            Some(memory) => memory.try_grow(bytes)?,
            None => self.memory = Some(scope.controls.reserve_query_memory(bytes)?),
        }
        self.changes.push(change);
        Ok(())
    }

    /// Checks and runs the actions of the changed keys, in the order in which
    /// the statement wrote the rows of `table`.
    pub(in crate::executor::execution) fn run_actions(
        self,
        scope: &ReferentialScope<'_>,
        table: &str,
    ) -> Result<(), QueryError> {
        for KeyChange { before, after } in &self.changes {
            super::assert_referenced_values_can_change(scope, table, before, after)?;
            super::preflight_update(scope, table, before, after)?;
            super::apply_referenced_update_actions(scope, table, before, after)?;
        }
        Ok(())
    }
}
