//! Runs the `ON UPDATE` actions of a changed row, and the changes that an
//! action makes to child rows. A changed child can itself have children.
//!
//! As in the walk of a delete, the rows that wait are kept on the heap, because
//! the data decides how long a chain of them is.

use std::borrow::Cow;
use std::mem::size_of;
use std::rc::Rc;

use cassie_mutations::write::referential_action::ForeignKeyAction;
use cassie_runtime::accounted::json::retained_bytes;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;
use cassie_storage::adapter::DocumentRef;

use super::super::{check_timeout, QueryError};
use super::child_rows::referencing_rows;
use super::delete_walk::{InboundKeys, KnownKeys};
use super::ReferentialScope;
use crate::catalog::FieldConstraint;
use crate::types::DataType;

/// What is left to do, the last entry first.
enum Pending<'a> {
    Row(ChangedRow<'a>),
    Children(ChildChange),
}

/// A written row whose changed keys its children still have to follow.
struct ChangedRow<'a> {
    table: Cow<'a, str>,
    before: Cow<'a, serde_json::Value>,
    after: Cow<'a, serde_json::Value>,
    keys: InboundKeys,
    next_key: usize,
    _memory: Option<QueryMemoryReservation>,
}

/// What an action stores in a referencing column.
pub(super) enum NewValue {
    /// The same value in every row. `None` is SQL NULL.
    Stored(Option<serde_json::Value>),
    /// The default of the column, which a sequence makes another for each row.
    Default,
}

/// New values for the referencing columns of `rows`.
struct ChildChange {
    table: String,
    columns: Vec<ColumnChange>,
    rows: std::vec::IntoIter<DocumentRef>,
}

struct ColumnChange {
    field: String,
    value: NewValue,
    /// A JSON column holds `null` as a value, so SQL NULL is its absence.
    absent_when_null: bool,
}

impl ChildChange {
    fn new(
        scope: &ReferentialScope<'_>,
        table: &str,
        rows: Vec<DocumentRef>,
        updates: Vec<(&str, NewValue)>,
    ) -> Self {
        let schema = scope.cassie.catalog.get_schema(table);
        let is_json = |name: &str| {
            schema
                .iter()
                .flat_map(|schema| &schema.fields)
                .find(|field| field.name == name)
                .is_some_and(|field| matches!(field.data_type, DataType::Json | DataType::Jsonb))
        };
        let columns = updates
            .into_iter()
            .map(|(field, value)| ColumnChange {
                absent_when_null: is_json(field),
                field: field.to_owned(),
                value,
            })
            .collect();
        Self {
            table: table.to_owned(),
            columns,
            rows: rows.into_iter(),
        }
    }

    /// Writes the new values to `child`. Returns its payload before and after,
    /// or `None` for a row that an earlier query of the statement changed.
    fn write(
        &self,
        scope: &ReferentialScope<'_>,
        child: DocumentRef,
    ) -> Result<Option<(serde_json::Value, serde_json::Value)>, QueryError> {
        let table = self.table.as_str();
        if scope.changed_by_earlier_query(table, &child.id) {
            return Ok(None);
        }
        let mut payload =
            child.payload.as_object().cloned().ok_or_else(|| {
                QueryError::General("stored row payload must be object".to_string())
            })?;
        for column in &self.columns {
            let value = match &column.value {
                NewValue::Stored(value) => value.clone(),
                NewValue::Default => {
                    scope
                        .cassie
                        .column_default_json(table, &column.field, scope.session)?
                }
            };
            if value.is_none() && column.absent_when_null {
                payload.remove(&column.field);
            } else {
                let value = value.unwrap_or(serde_json::Value::Null);
                payload.insert(column.field.clone(), value);
            }
        }
        let mut payload = serde_json::Value::Object(payload);
        scope.cassie.discard_stale_vector_embeddings(
            scope.session,
            table,
            &mut payload,
            self.columns.iter().map(|column| column.field.as_str()),
        )?;
        let payload = scope
            .cassie
            .prepare_document_write_for_session(
                scope.session,
                table,
                payload,
                false,
                Some(&child.id),
            )
            .map_err(QueryError::from)?;
        scope.claim_with_statement(table, &child.id);
        let document = super::write_checked_row(scope, table, &child.id, &child.payload, payload)?;
        Ok(Some((child.payload, document.payload)))
    }
}

impl ChangedRow<'_> {
    fn child(
        scope: &ReferentialScope<'_>,
        table: String,
        (before, after): (serde_json::Value, serde_json::Value),
        keys: InboundKeys,
    ) -> Result<Self, QueryError> {
        let payloads = add(retained_bytes(&before)?, retained_bytes(&after)?)?;
        // The row waits beside the entry of its own children.
        let entries = add(2 * size_of::<Pending<'_>>(), table.len())?;
        let memory = scope
            .controls
            .reserve_query_memory(add(entries, payloads)?)?;
        Ok(Self {
            table: Cow::Owned(table),
            before: Cow::Owned(before),
            after: Cow::Owned(after),
            keys,
            next_key: 0,
            _memory: Some(memory),
        })
    }

    /// The change that the action of `constraint` makes to the rows that refer
    /// to this one, if there are any.
    fn child_change(
        &self,
        scope: &ReferentialScope<'_>,
        (child_table, constraint): (&str, &FieldConstraint),
    ) -> Result<Option<ChildChange>, QueryError> {
        let (Some(before), Some(after)) = (self.before.as_object(), self.after.as_object()) else {
            return Ok(None);
        };
        if !super::changes_key(constraint, before, after) {
            return Ok(None);
        }
        let Some(parent) = super::parent_key(scope.cassie, &self.table, constraint, before) else {
            return Ok(None);
        };
        let rows = referencing_rows(scope, child_table, constraint, &parent)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let action = ForeignKeyAction::parse(constraint.foreign_key_on_update.as_deref());
        let updates = match action {
            ForeignKeyAction::Cascade => {
                super::cascaded_values(scope, (child_table, constraint), &self.table, after)?
            }
            ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault => {
                super::stored_by_action(constraint, action)
            }
            ForeignKeyAction::NoAction | ForeignKeyAction::Restrict => return Ok(None),
        };
        Ok(Some(ChildChange::new(scope, child_table, rows, updates)))
    }
}

pub(super) fn apply_referenced_update_actions(
    scope: &ReferentialScope<'_>,
    table: &str,
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> Result<(), QueryError> {
    check_timeout(scope.controls)?;
    let mut known = KnownKeys::default();
    let keys = known.of(scope, table)?;
    if keys.is_empty() {
        return Ok(());
    }
    let row = ChangedRow {
        table: Cow::Borrowed(table),
        before: Cow::Borrowed(before),
        after: Cow::Borrowed(after),
        keys,
        next_key: 0,
        _memory: None,
    };
    run(scope, known, Pending::Row(row))
}

/// Gives the columns of `updates` new values in every one of `child_rows`.
pub(super) fn set_child_reference_values(
    scope: &ReferentialScope<'_>,
    child_table: &str,
    child_rows: Vec<DocumentRef>,
    updates: Vec<(&str, NewValue)>,
) -> Result<(), QueryError> {
    let change = ChildChange::new(scope, child_table, child_rows, updates);
    run(scope, KnownKeys::default(), Pending::Children(change))
}

/// Does `first` and all that follows from it: the children of a row before the
/// next row beside it.
fn run(
    scope: &ReferentialScope<'_>,
    mut known: KnownKeys,
    first: Pending<'_>,
) -> Result<(), QueryError> {
    let mut pending = vec![first];
    while let Some(last) = pending.last_mut() {
        check_timeout(scope.controls)?;
        let next = match last {
            Pending::Children(change) => {
                let Some(child) = change.rows.next() else {
                    pending.pop();
                    continue;
                };
                let Some(payloads) = change.write(scope, child)? else {
                    continue;
                };
                let keys = known.of(scope, &change.table)?;
                if keys.is_empty() {
                    continue;
                }
                let table = change.table.clone();
                Pending::Row(ChangedRow::child(scope, table, payloads, keys)?)
            }
            Pending::Row(row) => {
                let keys = Rc::clone(&row.keys);
                let Some((child_table, constraint)) = keys.get(row.next_key) else {
                    pending.pop();
                    continue;
                };
                row.next_key += 1;
                let Some(change) = row.child_change(scope, (child_table, constraint))? else {
                    continue;
                };
                Pending::Children(change)
            }
        };
        pending.push(next);
    }
    Ok(())
}
