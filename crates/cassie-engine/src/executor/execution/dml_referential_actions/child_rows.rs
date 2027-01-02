//! Finds the rows that reference a parent row through a foreign key.
//!
//! An index on the referencing column names them. Without one the child table
//! is read, and a statement that changes many parents reads it only twice: once
//! for its first parent, and once for all the others.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::super::{check_timeout, QueryError};
use super::ReferentialScope;
use crate::app::{
    foreign_key_checks::{key_for_type, stored_field_type, stored_field_types},
    Cassie, CassieSession, TransactionRowChange,
};
use crate::catalog::{collections::CollectionStorageMode, FieldConstraint};
use crate::types::semantic::SemanticKey;
use crate::types::semantic_index::KeyedMap;
use crate::types::DataType;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{DocumentRef, RowDecode};

const SCAN_BATCH_ROWS: usize = 1024;

/// What a statement has read of the tables that reference the rows it changes.
///
/// Every row that is found is read again before it is used, so a row that has
/// changed since only has to be added here under its new key.
#[derive(Default)]
pub(in crate::executor::execution) struct ChildRows(RefCell<BTreeMap<Reference, RowsByKey>>);

/// The same child fields can reference more than one parent, with different key
/// types.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Reference {
    child_table: String,
    child_fields: Vec<String>,
    parent_table: String,
    parent_columns: Vec<String>,
}

/// The ids of a table's rows by the parent key they reference.
struct RowsByKey {
    ids: KeyedMap<SemanticKey, Vec<String>>,
    parent_types: Vec<Option<DataType>>,
    memory: QueryMemoryReservation,
    extent: Extent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Extent {
    /// Only the keys that were asked for, each read on its own.
    Requested,
    /// As [`Self::Requested`], because the whole table does not fit in memory.
    TooLarge,
    /// Every key of the table.
    Whole,
}

impl RowsByKey {
    fn new(
        extent: Extent,
        parent_types: Vec<Option<DataType>>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        Ok(Self {
            ids: KeyedMap::new(Some(controls))?,
            parent_types,
            memory: controls.reserve_query_memory(0)?,
            extent,
        })
    }

    fn add(&mut self, key: SemanticKey, id: &str) -> Result<(), CassieError> {
        self.memory
            .try_grow(id.len().saturating_add(std::mem::size_of::<String>()))?;
        self.ids.entry(key)?.or_default().push(id.to_owned());
        Ok(())
    }

    /// Whether the rows of `key` are here if the table has any.
    fn covers(&self, key: &SemanticKey) -> bool {
        self.extent == Extent::Whole || self.ids.get(key).is_some()
    }
}

/// The key of a parent row that its children reference.
pub(super) struct ParentKey<'a> {
    pub(super) table: &'a str,
    pub(super) columns: Vec<&'a str>,
    pub(super) values: Vec<&'a serde_json::Value>,
}

impl ChildRows {
    /// Records that a row of `table` now is `payload`.
    pub(super) fn changed(
        &self,
        cassie: &Cassie,
        table: &str,
        id: &str,
        payload: &serde_json::Value,
    ) {
        self.0.borrow_mut().retain(|reference, rows| {
            if !crate::catalog::name_matches(&reference.child_table, table) {
                return true;
            }
            let schema = cassie.catalog.get_schema(&reference.child_table);
            let key = match referenced_key(
                schema.as_ref(),
                &reference.child_fields,
                &rows.parent_types,
                payload,
            ) {
                Ok(Some(key)) => key,
                Ok(None) => return true,
                Err(_) => return false,
            };
            // Without memory for the row, the table is read again.
            !rows.covers(&key) || rows.add(key, id).is_ok()
        });
    }

    /// Forgets everything, because rows were added that this has not seen.
    pub(in crate::executor::execution) fn forget(&self) {
        self.0.borrow_mut().clear();
    }

    fn ids(
        &self,
        scope: &ReferentialScope<'_>,
        reference: Reference,
        parent_types: &[Option<DataType>],
        key: &SemanticKey,
    ) -> Result<Vec<String>, QueryError> {
        let mut tables = self.0.borrow_mut();
        let mut known = tables.remove(&reference);
        if !known.as_ref().is_some_and(|known| known.covers(key)) {
            let read = |only, extent| scan(scope, &reference, parent_types, only, extent);
            known = Some(match known {
                None => read(Some(key), Extent::Requested)?,
                Some(known) if known.extent == Extent::TooLarge => {
                    drop(known);
                    read(Some(key), Extent::TooLarge)?
                }
                Some(known) => {
                    drop(known);
                    match read(None, Extent::Whole) {
                        Err(QueryError::Cassie(CassieError::ResourceLimit(_))) => {
                            read(Some(key), Extent::TooLarge)?
                        }
                        scanned => scanned?,
                    }
                }
            });
        }
        let known = known.expect("the table was just read");
        let ids = known.ids.get(key).cloned().unwrap_or_default();
        tables.insert(reference, known);
        Ok(ids)
    }
}

/// The parent key that the row `payload` holds in `fields`, unless one of them is
/// SQL NULL, so that it references nothing. A JSON column can hold `null` as a
/// value.
fn referenced_key(
    schema: Option<&cassie_catalog::CollectionSchema>,
    fields: &[impl AsRef<str>],
    parent_types: &[Option<DataType>],
    payload: &serde_json::Value,
) -> Result<Option<SemanticKey>, CassieError> {
    let mut keys = Vec::with_capacity(fields.len());
    for (field, data_type) in fields.iter().zip(parent_types) {
        let field = field.as_ref();
        let value = payload.get(field);
        let Some(value) =
            value.filter(|_| !crate::app::field_value_is_sql_null(value, schema, field))
        else {
            return Ok(None);
        };
        keys.push(key_for_type(data_type.as_ref(), value)?);
    }
    Ok(Some(SemanticKey::joined(keys)))
}

/// Reads the rows of `child_table` that hold `only`, or all of them.
fn scan(
    scope: &ReferentialScope<'_>,
    reference: &Reference,
    parent_types: &[Option<DataType>],
    only: Option<&SemanticKey>,
    extent: Extent,
) -> Result<RowsByKey, QueryError> {
    let ReferentialScope {
        cassie,
        session,
        controls,
        ..
    } = *scope;
    let child_table = reference.child_table.as_str();
    let fields = reference.child_fields.as_slice();
    let mut rows = RowsByKey::new(extent, parent_types.to_vec(), controls)?;
    if let Some(only) = only {
        rows.ids.entry(only.clone())?.or_default();
    }
    let schema = cassie.catalog.get_schema(child_table);
    let mut visit = |id: &str, payload: &serde_json::Value| -> Result<(), QueryError> {
        let Some(key) = referenced_key(schema.as_ref(), fields, parent_types, payload)? else {
            return Ok(());
        };
        if only.is_none_or(|only| *only == key) {
            rows.add(key, id)?;
        }
        Ok(())
    };
    if let Some(session) = session.filter(|session| truncated(cassie, session, child_table)) {
        let staged = session.staged_write_snapshot(child_table);
        for (id, change) in staged.ordered_changes().iter() {
            check_timeout(controls)?;
            if let TransactionRowChange::Upsert(payload) = change {
                visit(id, &payload.unpack())?;
            }
        }
        return Ok(rows);
    }
    let decode = RowDecode::Projected(
        fields
            .iter()
            .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(field))
            .collect(),
    );
    if let Some(mut cursor) =
        cassie.open_session_row_cursor(session, child_table, decode, controls)?
    {
        loop {
            check_timeout(controls)?;
            let page = cursor.next_accounted_documents(&cassie.midge, SCAN_BATCH_ROWS, controls)?;
            if page.is_empty() {
                break;
            }
            for document in &page {
                let document = document.document();
                visit(&document.id, &document.payload)?;
            }
        }
    } else {
        for batch in
            cassie.scan_documents_batched_for_session(session, child_table, SCAN_BATCH_ROWS)?
        {
            check_timeout(controls)?;
            for document in &batch {
                visit(&document.id, &document.payload)?;
            }
        }
    }
    Ok(rows)
}

/// The rows of `child_table` that reference `parent`, in the order of their ids.
pub(super) fn referencing_rows(
    scope: &ReferentialScope<'_>,
    child_table: &str,
    constraint: &FieldConstraint,
    parent: &ParentKey<'_>,
) -> Result<Vec<DocumentRef>, QueryError> {
    #[cfg(test)]
    super::stack_tests::note_stack_position();
    check_timeout(scope.controls)?;
    let fields = constraint
        .foreign_key_columns()
        .into_iter()
        .map(|(field, _)| field)
        .collect::<Vec<_>>();
    let parent_types = stored_field_types(&scope.cassie.catalog, parent.table, &parent.columns);
    let key = SemanticKey::joined(
        parent_types
            .iter()
            .zip(&parent.values)
            .map(|(data_type, value)| key_for_type(data_type.as_ref(), value))
            .collect::<Result<Vec<_>, _>>()?,
    );
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    let mut ids = match indexed_ids(
        scope.cassie,
        scope.session,
        child_table,
        (&fields, &parent.values),
        &parent_types,
        scope.controls,
    )? {
        Some(ids) => ids,
        None => scope.children.ids(
            scope,
            Reference {
                child_table: child_table.to_owned(),
                child_fields: owned(&fields),
                parent_table: parent.table.to_owned(),
                parent_columns: owned(&parent.columns),
            },
            &parent_types,
            &key,
        )?,
    };
    ids.sort_unstable();
    ids.dedup();
    let child_schema = scope.cassie.catalog.get_schema(child_table);
    let mut rows = Vec::new();
    for id in ids {
        check_timeout(scope.controls)?;
        let row = scope
            .cassie
            .get_document_for_session(scope.session, child_table, &id)?;
        if let Some(row) = row {
            let held = referenced_key(child_schema.as_ref(), &fields, &parent_types, &row.payload)?;
            if held.as_ref() == Some(&key) {
                rows.push(row);
            }
        }
    }
    Ok(rows)
}

/// What the indexes of a child table tell about some parent keys.
pub(crate) enum IndexedReference {
    /// No index can tell.
    NoIndex,
    Missing,
    /// A row holds this key.
    Held(Vec<serde_json::Value>),
}

/// Whether a row of the child table holds one of the parent `keys`, each with
/// its values, in `fields`. `None` when no index can tell.
///
/// # Errors
/// Returns an error when a read fails or is interrupted.
pub(crate) fn index_finds_reference<'a>(
    cassie: &Cassie,
    session: &CassieSession,
    (child_table, fields): (&str, &[&str]),
    parent_types: &[Option<DataType>],
    keys: impl Iterator<Item = (&'a SemanticKey, &'a Vec<serde_json::Value>)>,
) -> Result<IndexedReference, CassieError> {
    let controls = session
        .statement_execution_controls()
        .cloned()
        .unwrap_or_else(|| {
            QueryExecutionControls::from_limits(&cassie.runtime.limits(), std::time::Instant::now())
        });
    for (key, values) in keys {
        let Some(ids) = indexed_ids(
            cassie,
            Some(session),
            child_table,
            (fields, &values.iter().collect::<Vec<_>>()),
            parent_types,
            &controls,
        )?
        else {
            return Ok(IndexedReference::NoIndex);
        };
        for id in ids {
            controls.check_interruption()?;
            let Some(row) = cassie.get_document_for_session(Some(session), child_table, &id)?
            else {
                continue;
            };
            let held =
                crate::app::foreign_key_checks::typed_row_key(parent_types, fields, &row.payload)?;
            if held.as_ref() == Some(key) {
                return Ok(IndexedReference::Held(values.clone()));
            }
        }
    }
    Ok(IndexedReference::Missing)
}

/// Every row of `child_table` whose `fields` can equal `values`, among others.
/// `None` when no index can tell. An index on one of the fields is enough.
fn indexed_ids(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    child_table: &str,
    (fields, values): (&[&str], &[&serde_json::Value]),
    parent_types: &[Option<DataType>],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<String>>, QueryError> {
    if session.is_some_and(|session| truncated(cassie, session, child_table))
        || cassie.catalog.collection_storage_mode(child_table)
            != Some(CollectionStorageMode::RowStore)
    {
        return Ok(None);
    }
    for ((field, value), parent_type) in fields.iter().zip(values).zip(parent_types) {
        // An index cannot tell a JSON null from a SQL NULL, or search the
        // child's encoding with a value encoded for a different parent type.
        if value.is_null() || stored_field_type(&cassie.catalog, child_table, field) != *parent_type
        {
            continue;
        }
        let field = crate::sql::ColumnIdentifierPath::stored_field_key(field);
        let found = super::super::scalar_equality_probe::probe_scalar_equality(
            cassie,
            session,
            child_table,
            (&field, (*value).clone()),
            controls,
        )?;
        if let Some(found) = found {
            return Ok(Some(found.ids.into_iter().collect()));
        }
    }
    Ok(None)
}

fn truncated(cassie: &Cassie, session: &CassieSession, child_table: &str) -> bool {
    cassie
        .catalog
        .collection_storage_id(child_table)
        .is_some_and(|id| session.has_truncated(id))
}
