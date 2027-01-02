//! Visits the rows that the delete of one row cascades to.
//!
//! The data decides how long a chain of rows is, and a thread whose stack
//! overflows ends the process. The rows that wait for their children are
//! therefore kept on the heap, charged to the memory of the statement.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::size_of;
use std::ops::ControlFlow;
use std::rc::Rc;

use cassie_mutations::write::referential_action::ForeignKeyAction;
use cassie_runtime::accounted::json::retained_bytes;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;
use cassie_storage::adapter::DocumentRef;

use super::super::{check_timeout, QueryError};
use super::child_rows::{referencing_rows, ParentKey};
use super::ReferentialScope;
use crate::catalog::FieldConstraint;

/// The foreign keys that refer to one table, each with the table that holds it.
pub(super) type InboundKeys = Rc<[(String, FieldConstraint)]>;

/// The inbound keys of the tables that a walk has reached.
#[derive(Default)]
pub(super) struct KnownKeys(BTreeMap<String, InboundKeys>);

impl KnownKeys {
    pub(super) fn of(
        &mut self,
        scope: &ReferentialScope<'_>,
        table: &str,
    ) -> Result<InboundKeys, QueryError> {
        if let Some(keys) = self.0.get(table) {
            return Ok(Rc::clone(keys));
        }
        let keys: InboundKeys = super::referencing_constraints(scope, table)?.into();
        self.0.insert(table.to_owned(), Rc::clone(&keys));
        Ok(keys)
    }
}

/// A foreign key through which other rows refer to a row that is deleted.
pub(super) struct Reference<'a> {
    pub(super) child_table: &'a str,
    pub(super) constraint: &'a FieldConstraint,
    pub(super) parent: &'a ParentKey<'a>,
    pub(super) action: ForeignKeyAction,
}

/// What one pass over the rows does with them.
pub(super) trait DeletePass {
    /// Whether [`Self::leave`] deletes the row. The children of a deleted row
    /// are gone, so that it costs nothing to reach the row once more, and the
    /// walk does not have to remember it.
    const DELETES_ROWS: bool = false;

    /// Handles the `rows` that refer to a row, of which there is at least one.
    /// Returns those that the pass visits next, or the error that ends it.
    fn follow(
        &mut self,
        scope: &ReferentialScope<'_>,
        reference: &Reference<'_>,
        rows: Vec<DocumentRef>,
    ) -> Result<ControlFlow<QueryError, Vec<DocumentRef>>, QueryError>;

    /// Called for a visited row, except the first one, after its children.
    fn leave(
        &mut self,
        _scope: &ReferentialScope<'_>,
        _table: &str,
        _row_id: &str,
    ) -> Result<(), QueryError> {
        Ok(())
    }
}

/// A row whose children are being visited.
struct OpenRow<'a> {
    table: Cow<'a, str>,
    row_id: Cow<'a, str>,
    payload: Cow<'a, serde_json::Value>,
    keys: InboundKeys,
    next_key: usize,
    /// The children to visit, which are rows of `child_table`.
    child_table: String,
    children: std::vec::IntoIter<DocumentRef>,
    _memory: Option<QueryMemoryReservation>,
}

impl<'a> OpenRow<'a> {
    fn first(
        (table, row_id, payload): (&'a str, &'a str, &'a serde_json::Value),
        keys: InboundKeys,
    ) -> Self {
        Self {
            table: Cow::Borrowed(table),
            row_id: Cow::Borrowed(row_id),
            payload: Cow::Borrowed(payload),
            keys,
            next_key: 0,
            child_table: String::new(),
            children: Vec::new().into_iter(),
            _memory: None,
        }
    }

    fn child(
        scope: &ReferentialScope<'_>,
        table: String,
        row: DocumentRef,
        keys: InboundKeys,
    ) -> Result<Self, QueryError> {
        let names = add(table.len(), row.id.len())?;
        let bytes = add(
            size_of::<Self>(),
            add(names, retained_bytes(&row.payload)?)?,
        )?;
        let memory = scope.controls.reserve_query_memory(bytes)?;
        Ok(Self {
            table: Cow::Owned(table),
            row_id: Cow::Owned(row.id),
            payload: Cow::Owned(row.payload),
            keys,
            next_key: 0,
            child_table: String::new(),
            children: Vec::new().into_iter(),
            _memory: Some(memory),
        })
    }

    /// Gives the rows that refer to this one through `constraint` to `pass`.
    fn follow(
        &self,
        scope: &ReferentialScope<'_>,
        (child_table, constraint): (&str, &FieldConstraint),
        pass: &mut impl DeletePass,
    ) -> Result<ControlFlow<QueryError, Vec<DocumentRef>>, QueryError> {
        let parent = self
            .payload
            .as_object()
            .and_then(|object| super::parent_key(scope.cassie, &self.table, constraint, object));
        let Some(parent) = parent else {
            return Ok(ControlFlow::Continue(Vec::new()));
        };
        let rows = referencing_rows(scope, child_table, constraint, &parent)?;
        let rows = super::without_deleted_row(rows, child_table, &self.table, &self.row_id);
        if rows.is_empty() {
            return Ok(ControlFlow::Continue(rows));
        }
        let reference = Reference {
            child_table,
            constraint,
            parent: &parent,
            action: ForeignKeyAction::parse(constraint.foreign_key_on_delete.as_deref()),
        };
        pass.follow(scope, &reference, rows)
    }
}

/// The rows that a walk does not visit again, so that it ends when rows refer to
/// each other in a circle.
struct VisitedRows {
    tables: BTreeMap<String, BTreeSet<String>>,
    memory: QueryMemoryReservation,
}

impl VisitedRows {
    fn row_bytes(row_id: &str) -> Result<usize, QueryError> {
        Ok(add(size_of::<String>(), row_id.len())?)
    }

    /// Whether the row is new.
    fn insert(&mut self, table: &str, row_id: &str) -> Result<bool, QueryError> {
        if !self.tables.contains_key(table) {
            self.memory.try_grow(Self::row_bytes(table)?)?;
            self.tables.insert(table.to_owned(), BTreeSet::new());
        }
        let rows = self.tables.get_mut(table).expect("the table was added");
        if rows.contains(row_id) {
            return Ok(false);
        }
        self.memory.try_grow(Self::row_bytes(row_id)?)?;
        Ok(rows.insert(row_id.to_owned()))
    }

    fn forget(&mut self, table: &str, row_id: &str) -> Result<(), QueryError> {
        let rows = self.tables.get_mut(table);
        if rows.is_some_and(|rows| rows.remove(row_id)) {
            let left = self.memory.bytes().saturating_sub(Self::row_bytes(row_id)?);
            self.memory.shrink_to(left);
        }
        Ok(())
    }
}

/// Visits the row `first`, given by its table, id and payload, and the rows
/// that `pass` follows from there: the children of a row before the next row
/// beside it. Returns the error with which the pass ended the walk, if it did.
pub(super) fn walk_delete<P: DeletePass>(
    scope: &ReferentialScope<'_>,
    first: (&str, &str, &serde_json::Value),
    pass: &mut P,
) -> Result<Option<QueryError>, QueryError> {
    check_timeout(scope.controls)?;
    let mut known = KnownKeys::default();
    let keys = known.of(scope, first.0)?;
    if keys.is_empty() {
        return Ok(None);
    }
    let mut visited = VisitedRows {
        tables: BTreeMap::new(),
        memory: scope.controls.reserve_query_memory(0)?,
    };
    visited.insert(first.0, first.1)?;
    let mut open = vec![OpenRow::first(first, keys)];
    while let Some(row) = open.last_mut() {
        check_timeout(scope.controls)?;
        if let Some(child) = row.children.next() {
            let keys = known.of(scope, &row.child_table)?;
            // A row to which no table can refer has no children to visit. The
            // walk leaves a row that it has already opened when it closes it.
            if keys.is_empty() {
                pass.leave(scope, &row.child_table, &child.id)?;
            } else if visited.insert(&row.child_table, &child.id)? {
                let child = OpenRow::child(scope, row.child_table.clone(), child, keys)?;
                open.push(child);
            }
            continue;
        }
        let keys = Rc::clone(&row.keys);
        if let Some((child_table, constraint)) = keys.get(row.next_key) {
            row.next_key += 1;
            match row.follow(scope, (child_table, constraint), pass)? {
                ControlFlow::Continue(children) => {
                    row.child_table.clone_from(child_table);
                    row.children = children.into_iter();
                }
                ControlFlow::Break(error) => return Ok(Some(error)),
            }
            continue;
        }
        let done = open.pop();
        if let Some(done) = done.filter(|_| !open.is_empty()) {
            pass.leave(scope, &done.table, &done.row_id)?;
            if P::DELETES_ROWS {
                visited.forget(&done.table, &done.row_id)?;
            }
        }
    }
    Ok(None)
}
