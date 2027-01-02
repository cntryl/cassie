//! Controlled preparation for the existing row-authoritative USING rewrite.
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;

use super::refresh_table_cardinality_stats;
use crate::app::foreign_key_checks::ForeignKeyReferences;
use crate::app::{Cassie, CassieSession, TransactionRowChange};
use crate::catalog::IndexMeta;
use crate::executor::batch::{BatchRow, RowAccess};
use crate::executor::filter::{self, EvaluationMemory};
use crate::executor::{scan, QueryError};
use crate::sql::ast::{AlterTableOperation, Expr};
use crate::sql::binder::{assignment_casts, IndexDefinition};
use crate::sql::ColumnIdentifierPath;
use crate::types::{ColumnName, DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::accounted::{json, AccountedVec};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{DocumentRef, RowDecode};

#[path = "schema_using_constraints.rs"]
mod constraints;
#[path = "schema_using_default.rs"]
mod default_change;
#[path = "schema_using_preview.rs"]
mod preview;

pub(super) use constraints::comparable_foreign_keys;
pub(super) use preview::Preserved;
use preview::Preview;

/// Rows with their ids, converted and ready to be stored.
type Prepared = AccountedVec<(String, serde_json::Value)>;

/// The binder has checked each reference against the table. Resolve its final
/// SQL component before exact lookup, so a stored name containing quotes
/// cannot shadow the column those quotes delimit.
struct UsingRow<'a>(&'a BatchRow);

impl UsingRow<'_> {
    fn lookup<'a, T>(&'a self, name: &str, read: impl FnOnce(&'a BatchRow, &str) -> T) -> T {
        if name.contains(['"', '.']) {
            if let Ok(column) = ColumnIdentifierPath::parse(name) {
                return read(self.0, column.final_name());
            }
        }
        read(self.0, name)
    }
}

impl RowAccess for UsingRow<'_> {
    fn query_memory(&self) -> Option<std::sync::Arc<QueryMemoryReservation>> {
        self.0.query_memory()
    }

    fn get(&self, name: &str) -> Option<&Value> {
        self.lookup(name, BatchRow::get)
    }

    fn column_type(&self, name: &str) -> Option<&DataType> {
        self.lookup(name, RowAccess::column_type)
    }

    fn entries(&self) -> &[(ColumnName, Value)] {
        self.0.entries()
    }

    fn entry_type(&self, index: usize) -> Option<&DataType> {
        self.0.entry_type(index)
    }

    fn has_array_types(&self) -> bool {
        self.0.has_array_types()
    }
}

/// What every row of one rewrite is converted and checked with.
struct Rewrite<'a> {
    table: &'a str,
    field: &'a str,
    data_type: &'a DataType,
    expression: &'a Expr,
    schema: CollectionSchema,
    rows: scan::RowTemplate,
    retyped: constraints::Retyped,
    _schema_memory: Option<QueryMemoryReservation>,
    _rows_memory: QueryMemoryReservation,
}

pub(super) struct PreparedUsing {
    field: String,
    data_type: DataType,
    stored: Prepared,
    staged: Vec<(String, Prepared)>,
    /// A multi-action ALTER checks the keys on its combined final image.
    references_prechecked: bool,
}

pub(super) struct Context<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) controls: &'a QueryExecutionControls,
}

impl Context<'_> {
    pub(super) fn prepare(
        &self,
        table: &str,
        operations: &[AlterTableOperation],
    ) -> Result<Vec<PreparedUsing>, QueryError> {
        let mut preview = Preview::new(self.cassie, table)?;
        let mut prepared = Vec::new();
        for operation in operations {
            if let AlterTableOperation::AlterColumnType {
                field,
                data_type,
                using,
            } = operation
            {
                let rewrite = self.rewrite(table, field, data_type, using)?;
                let stored = self.stored_rows(&rewrite)?;
                let staged = self.staged_rows(&rewrite)?;
                let using = PreparedUsing {
                    field: field.clone(),
                    data_type: data_type.clone(),
                    stored,
                    staged,
                    references_prechecked: true,
                };
                preview.retype(field, data_type, &rewrite.retyped.constraints);
                self.validate_preview(&using, &preview)?;
                preview.preserved.remember_all(table, &using);
                prepared.push(using);
            } else {
                preview.apply(operation)?;
            }
        }
        let changed = prepared
            .iter()
            .map(|using| using.field.as_str())
            .collect::<Vec<_>>();
        self.validate_final_preview(&preview, &changed)?;
        Ok(prepared)
    }

    fn validate_final_preview(
        &self,
        preview: &Preview<'_>,
        changed: &[&str],
    ) -> Result<(), QueryError> {
        let rows = self
            .cassie
            .scan_documents_batched_for_session(self.session, preview.table, 1024)
            .map_err(QueryError::from)?;
        let mut references = ForeignKeyReferences::default();
        let keys = preview.changed_keys();
        let mut payloads = Vec::new();
        for document in rows.into_iter().flatten() {
            let payload = preview.row(preview.table, &document.id, document.payload);
            if preview.has_every_default(&payload) {
                preview.check(&payload)?;
            }
            preview.collect(&payload, &keys, &mut references)?;
            payloads.push(payload);
        }
        self.validate_references(
            preview.table,
            &preview.schema,
            &references,
            payloads,
            changed,
        )
    }

    fn validate_preview(
        &self,
        prepared: &PreparedUsing,
        preview: &Preview<'_>,
    ) -> Result<(), QueryError> {
        let staged = self
            .session
            .map(|session| session.staged_write_snapshot(preview.table));
        let replaced = |id: &String| {
            staged
                .as_ref()
                .is_some_and(|changes| changes.ordered_changes().contains_key(id))
        };
        let stored = prepared.stored.as_slice().iter();
        let stored = stored
            .filter(|(id, _)| !replaced(id))
            .map(|(id, payload)| preview.row(preview.table, id, payload.clone()));
        let changed = prepared.staged.iter().flat_map(|(collection, changes)| {
            let changes = changes.as_slice().iter();
            changes.map(move |(id, payload)| preview.row(collection, id, payload.clone()))
        });
        // Check each converted value now. The other end of a foreign key
        // can still change before this statement's final preview.
        for payload in stored
            .chain(changed)
            .filter(|row| preview.has_every_default(row))
        {
            preview.check(&payload)?;
        }
        Ok(())
    }

    fn validate_references(
        &self,
        table: &str,
        schema: &CollectionSchema,
        references: &ForeignKeyReferences,
        rows: Vec<serde_json::Value>,
        changed: &[&str],
    ) -> Result<(), QueryError> {
        let rows = rows
            .into_iter()
            .map(|payload| (table.to_owned(), payload))
            .collect::<Vec<_>>();
        self.cassie.validate_foreign_key_references_with_rows(
            self.session,
            table,
            references,
            &rows,
            Some((schema, self.controls)),
        )?;
        self.validate_inbound_references(schema, &rows, changed)
    }

    fn rewrite<'a>(
        &self,
        table: &'a str,
        field: &'a str,
        data_type: &'a DataType,
        expression: &'a Expr,
    ) -> Result<Rewrite<'a>, QueryError> {
        self.controls.check_interruption()?;
        let (schema, schema_memory) = self
            .cassie
            .catalog
            .clone_schema_with_controls(table, self.controls)?;
        let schema = schema.ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let rows = scan::RowTemplate::for_using(&schema);
        let rows_memory = self.controls.reserve_query_memory(rows.shared_bytes()?)?;
        let retyped = self.retyped(table, &schema, field, data_type)?;
        Ok(Rewrite {
            table,
            field,
            data_type: data_type.flattened(),
            expression,
            schema,
            rows,
            retyped,
            _schema_memory: schema_memory,
            _rows_memory: rows_memory,
        })
    }

    /// The stored rows of the table with their new values.
    fn stored_rows(&self, rewrite: &Rewrite<'_>) -> Result<Prepared, QueryError> {
        let staged = self
            .session
            .map(|session| session.staged_write_snapshot(rewrite.table));
        let mut prepared = AccountedVec::try_new(self.controls)?;
        self.cassie.midge.scan_rows_until_with_traversal(
            rewrite.table,
            RowDecode::Full,
            cassie_storage::adapter::RowTraversal::CompleteSource,
            &self.controls.storage_request(),
            |document| {
                // A row that the transaction has replaced or deleted holds no
                // value that still has to keep to the constraints.
                let current = !staged
                    .as_ref()
                    .is_some_and(|rows| rows.ordered_changes().contains_key(&document.id));
                self.convert(rewrite, document, current, &mut prepared)?;
                #[cfg(test)]
                AFTER_PREPARED.with(|slot| {
                    if let Some(cancellation) = slot.borrow_mut().take() {
                        cancellation.cancel();
                    }
                });
                Ok::<_, QueryError>(true)
            },
        )?;
        self.controls.check_interruption()?;
        Ok(prepared)
    }

    /// The rows that the transaction has staged for the table, converted in the
    /// same way, under the name each was staged with.
    fn staged_rows(&self, rewrite: &Rewrite<'_>) -> Result<Vec<(String, Prepared)>, QueryError> {
        let mut converted = Vec::new();
        let Some(session) = self.session else {
            return Ok(converted);
        };
        for collection in session.transaction_write_collections() {
            if !crate::catalog::name_matches(&collection, rewrite.table) {
                continue;
            }
            let mut prepared = AccountedVec::try_new(self.controls)?;
            let staged = session.staged_write_snapshot(&collection);
            for (id, change) in staged.ordered_changes().iter() {
                let TransactionRowChange::Upsert(payload) = change else {
                    continue;
                };
                let document = DocumentRef {
                    id: id.clone(),
                    payload: payload.unpack().into_owned(),
                };
                self.convert(rewrite, document, true, &mut prepared)?;
            }
            converted.push((collection, prepared));
        }
        Ok(converted)
    }

    /// Adds `document` with its new value to `prepared`. The constraints apply
    /// to a `current` row.
    fn convert(
        &self,
        rewrite: &Rewrite<'_>,
        document: DocumentRef,
        current: bool,
        prepared: &mut Prepared,
    ) -> Result<(), QueryError> {
        let _row_memory = self
            .controls
            .reserve_query_memory(row_bytes(&document, &rewrite.schema)?)?;
        let row = rewrite.rows.document_row(&document);
        let row = scan::hydrate_character_arrays(row, self.controls)?;
        let (value, _memory) = self.evaluated(rewrite.expression, &row)?;
        let bytes = mul(
            add(
                add(
                    json::retained_bytes(&document.payload)?,
                    json_value_bytes(&value, self.controls)?,
                )?,
                add(document.id.capacity(), add(rewrite.field.len(), 1024)?)?,
            )?,
            4,
        )?;
        prepared.try_push_with_result(bytes, || {
            let payload = self.row_with_value(rewrite, document.payload, value)?;
            if current {
                rewrite.retyped.verify(rewrite.table, &payload)?;
                self.verify_domain(&rewrite.retyped, &payload)?;
            }
            Ok((document.id, payload))
        })?;
        Ok(())
    }

    /// The value that `expression` has for `row`, with the memory admitted for it.
    fn evaluated(
        &self,
        expression: &Expr,
        row: &BatchRow,
    ) -> Result<(Value, (QueryMemoryReservation, EvaluationMemory)), QueryError> {
        let row = UsingRow(row);
        let expression_memory = self.controls.reserve_query_memory(
            crate::executor::execution::source::source_set_function::argument_scratch(
                expression,
                &[],
                &row,
            )?,
        )?;
        let memory = EvaluationMemory::new(self.controls)?;
        let functions = std::collections::HashMap::new();
        let value = filter::evaluate_source_argument(
            &row,
            expression,
            &[],
            &functions,
            self.session,
            self.controls,
            &memory,
        )?;
        Ok((value, (expression_memory, memory)))
    }

    /// `payload` with `value` in the column.
    fn row_with_value(
        &self,
        rewrite: &Rewrite<'_>,
        mut payload: serde_json::Value,
        value: Value,
    ) -> Result<serde_json::Value, CassieError> {
        let (field, data_type) = (rewrite.field, rewrite.data_type);
        // SQL NULL in a JSON column is an absent member, never JSON null.
        let sql_null_json =
            matches!(data_type, DataType::Json | DataType::Jsonb) && matches!(value, Value::Null);
        let value = self.stored(field, data_type, value)?;
        let object = payload.as_object_mut().ok_or_else(|| {
            CassieError::from(QueryError::General(format!(
                "row in '{}' is not an object",
                rewrite.table
            )))
        })?;
        if sql_null_json {
            object.remove(field);
        } else {
            object.insert(field.to_owned(), value);
        }
        Ok(payload)
    }

    /// `value` as the column `field` of the type `data_type` stores it, through
    /// the same assignment INSERT uses, so a JSON/JSONB text result becomes a
    /// document, not a string.
    fn stored(
        &self,
        field: &str,
        data_type: &DataType,
        value: Value,
    ) -> Result<serde_json::Value, CassieError> {
        // A character array takes its lengths as an assignment applies them:
        // trailing spaces may go, nothing else.
        let value = match value {
            value @ Value::Array(_) if assignment_casts::character_array(data_type) => {
                filter::cast_value_in(&value, data_type, Some(self.controls))
                    .map_err(CassieError::from)?
            }
            value => value,
        };
        let value = match value {
            Value::Array(array) => array.to_storage_json(),
            value => crate::executor::execution::dml::value_to_json_for_field(
                field,
                &value,
                data_type,
                self.session,
            )
            .map_err(CassieError::from)?,
        };
        // Reject a result the target column cannot store before the rewrite
        // deletes or retypes anything.
        if assignment_casts::has_modifier(data_type) {
            Cassie::validate_value_against_data_type(field, data_type, &value)?;
        }
        crate::midge::row_blob::encode_compact_value(data_type, &value)?;
        Ok(value)
    }

    /// Stages the converted rows in place of the ones they were made from.
    fn stage_again(
        &self,
        field: &str,
        staged: Vec<(String, Prepared)>,
        preserved: &Preserved,
    ) -> Result<(), QueryError> {
        let Some(session) = self.session else {
            return Ok(());
        };
        for (collection, rows) in staged {
            let (rows, _memory) = rows.into_parts();
            for (id, mut payload) in rows {
                preserved.restore(&mut payload, &collection, &id);
                payload =
                    self.overlay_latest_payload(&collection, &id, field, &payload, preserved)?;
                session.stage_document_write(&collection, id, &payload)?;
            }
        }
        Ok(())
    }

    pub(super) fn apply(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        using: &Expr,
    ) -> Result<(), QueryError> {
        let rewrite = self.rewrite(table, field, data_type, using)?;
        let stored = self.stored_rows(&rewrite)?;
        let staged = self.staged_rows(&rewrite)?;
        let prepared = PreparedUsing {
            field: field.to_owned(),
            data_type: data_type.clone(),
            stored,
            staged,
            references_prechecked: false,
        };
        self.apply_prepared(table, prepared, &mut Preserved::default())
    }

    pub(super) fn apply_prepared(
        &self,
        table: &str,
        prepared: PreparedUsing,
        preserved: &mut Preserved,
    ) -> Result<(), QueryError> {
        let PreparedUsing {
            field,
            data_type,
            stored,
            staged,
            references_prechecked,
        } = prepared;
        let default_change = self.default_change(table, &field, data_type.flattened())?;
        let (mut prepared, prepared_memory) = stored.into_parts();
        for (id, payload) in &mut prepared {
            preserved.restore(payload, table, id);
            *payload = self.overlay_latest_payload(table, id, &field, payload, preserved)?;
        }
        preserved.remember(&field, table, &prepared);
        for (collection, rows) in &staged {
            preserved.remember(&field, collection, rows.as_slice());
        }
        let mut writes = AccountedVec::try_new(self.controls)?;
        for (id, payload) in prepared {
            writes.try_push_with(0, || (Some(id), payload))?;
        }
        let (writes, write_memory) = writes.into_parts();
        // Complete conversion and admission before the existing mutation sequence starts.
        #[cfg(test)]
        {
            AT_REWRITE.with(|slot| {
                slot.set((
                    prepared_memory.bytes(),
                    write_memory.bytes(),
                    self.controls.current_query_memory_bytes(),
                ));
            });
            BEFORE_REWRITE.with(|slot| {
                if let Some(cancellation) = slot.borrow_mut().take() {
                    cancellation.cancel();
                }
            });
        }
        let rows = self.rewritten_rows(table, &field, &writes, &staged, preserved)?;
        let (retyped, indexes) =
            self.validate_rewritten(table, &field, &data_type, rows, references_prechecked)?;
        self.controls.check_interruption()?;
        let replaced = writes.iter().filter_map(|(id, _)| id.clone());
        self.cassie.midge.delete_documents(table, replaced)?;
        self.cassie.midge.alter_collection_column_type(
            table,
            &field,
            data_type.clone(),
            &indexes,
        )?;
        if !writes.is_empty() {
            self.cassie.midge.put_documents(table, writes)?;
        }
        self.cassie
            .catalog
            .set_collection_field_type(table, &field, data_type.flattened().clone());
        self.cassie
            .catalog
            .set_collection_field_domain(table, &field, data_type.domain());
        self.publish_checks(table, &field, &retyped)?;
        self.publish_default(table, &field, default_change)?;
        for index in indexes {
            self.cassie.catalog.register_index(index);
        }
        // PostgreSQL resets the strategy to the new type's default and clears
        // the compression method whenever the column type is replaced.
        super::super::column_storage_command::reset_column_storage(self.cassie, table, &field)?;
        self.stage_again(&field, staged, preserved)?;
        self.cassie.bump_schema_epoch_and_invalidate_query_cache()?;
        drop(write_memory);
        drop(prepared_memory);
        refresh_table_cardinality_stats(self.cassie, table)
    }

    /// The rows as the rewrite leaves them, without those that are gone.
    fn rewritten_rows(
        &self,
        table: &str,
        field: &str,
        writes: &[(Option<String>, serde_json::Value)],
        staged: &[(String, Prepared)],
        preserved: &Preserved,
    ) -> Result<Vec<serde_json::Value>, QueryError> {
        let mut rows = std::collections::BTreeMap::new();
        for (id, payload) in writes {
            let id = id.clone().expect("prepared rewrite ID");
            if self
                .cassie
                .get_document_for_session(self.session, table, &id)
                .map_err(QueryError::from)?
                .is_some()
            {
                rows.insert((table.to_owned(), id), payload.clone());
            }
        }
        for (collection, changes) in staged {
            for (id, payload) in changes.as_slice() {
                let mut payload = payload.clone();
                preserved.restore(&mut payload, collection, id);
                payload =
                    self.overlay_latest_payload(collection, id, field, &payload, preserved)?;
                rows.insert((collection.clone(), id.clone()), payload);
            }
        }
        Ok(rows.into_values().collect())
    }

    /// Checks the rewritten `rows` against the constraints and unique indexes of
    /// the table, whose indexes it returns as the new type of `field` makes them.
    fn validate_rewritten(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        rows: Vec<serde_json::Value>,
        references_prechecked: bool,
    ) -> Result<(constraints::Retyped, Vec<IndexMeta>), QueryError> {
        let schema = self
            .cassie
            .catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let retyped = self.retyped(table, &schema, field, data_type)?;
        let mut constraints = self.cassie.catalog.get_constraints(table);
        preview::replace_checks(&mut constraints, field, &retyped.constraints);
        let schema = Some(&retyped.schema);
        for payload in &rows {
            Cassie::validate_row_constraints_in(schema, table, payload, &constraints)?;
        }
        let indexes = self.indexes_with_type(table, field, data_type, &rows.iter())?;
        for index in indexes.iter().filter(|index| index.unique) {
            let definition = self.cassie.index_key_definition_with_type(
                table,
                index,
                field,
                data_type.flattened(),
            )?;
            let mut keys = std::collections::HashMap::new();
            for payload in &rows {
                let Some(key) = definition.key_of(payload)? else {
                    continue;
                };
                let (encoded, memory) = key.into_encoded();
                if keys.insert(encoded, memory).is_some() {
                    let details = index.unique_violation_details(table);
                    return Err(CassieError::UniqueViolation {
                        detail: cassie_runtime::row_key_text(&details.column, payload)
                            .map(|key| format!("{key} is duplicated.")),
                        table: details.table,
                        column: details.column,
                        constraint: details.constraint,
                    }
                    .into());
                }
            }
        }
        if !references_prechecked {
            let mut references = ForeignKeyReferences::default();
            constraints.retain(|constraint| {
                !constraint.foreign_key_not_valid() && preview::key_joins(constraint, table, field)
            });
            for payload in &rows {
                references.collect(table, &constraints, payload, schema)?;
            }
            self.validate_references(table, &retyped.schema, &references, rows, &[field])?;
        }
        Ok((retyped, indexes))
    }

    fn overlay_latest_payload(
        &self,
        collection: &str,
        id: &str,
        field: &str,
        converted: &serde_json::Value,
        preserved: &Preserved,
    ) -> Result<serde_json::Value, QueryError> {
        let Some(latest) = self
            .cassie
            .get_document_for_session(self.session, collection, id)
            .map_err(QueryError::from)?
        else {
            return Ok(converted.clone());
        };
        let mut payload = latest.payload;
        preserved.restore(&mut payload, collection, id);
        let object = payload
            .as_object_mut()
            .ok_or_else(|| QueryError::General(format!("row '{id}' is not an object")))?;
        if let Some(value) = converted.get(field) {
            object.insert(field.to_owned(), value.clone());
        } else {
            object.remove(field);
        }
        Ok(payload)
    }
}

impl Context<'_> {
    /// The evaluated indexes of `table` as they compute their keys from the new
    /// type of `field`. Fails, while the rows still have their old values, for a
    /// type that an index refuses and for a new value without a key.
    fn indexes_with_type<'a>(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        payloads: &(impl Iterator<Item = &'a serde_json::Value> + Clone),
    ) -> Result<Vec<IndexMeta>, QueryError> {
        let catalog = &self.cassie.catalog;
        let mut indexes = catalog.list_indexes(table);
        indexes.retain(|index| index.is_evaluated() && !index.is_outdated());
        if indexes.is_empty() {
            return Ok(indexes);
        }
        let schema = catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let mut altered = schema.clone();
        for stored in &mut altered.fields {
            if stored.name == field {
                stored.data_type.clone_from(data_type.flattened());
            }
        }
        let context = self.cassie.binding_context_for_session(self.session);
        for index in &mut indexes {
            *index = IndexDefinition::with_types(index, &schema, &altered, catalog, &context)?;
            let keys = self.cassie.index_key_definition_with_type(
                table,
                index,
                field,
                data_type.flattened(),
            )?;
            for payload in payloads.clone() {
                self.controls.check_interruption()?;
                keys.key_of(payload)?;
            }
        }
        Ok(indexes)
    }
}

fn row_bytes(document: &DocumentRef, schema: &CollectionSchema) -> Result<usize, CassieError> {
    let mut bytes = add(1024, mul(json::retained_bytes(&document.payload)?, 8)?)?;
    bytes = add(bytes, mul(document.id.capacity(), 8)?)?;
    bytes = add(bytes, mul(schema.fields.len(), 512)?)?;
    for field in &schema.fields {
        bytes = add(
            bytes,
            add(
                mul(field.name.len(), 128)?,
                mul(data_type_clone_bytes(&field.data_type)?, 8)?,
            )?,
        )?;
    }
    Ok(bytes)
}

fn json_value_bytes(
    value: &Value,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    controls.check_interruption()?;
    let bytes = match value {
        Value::Typed(typed) => cassie_runtime::native_result_text_bound(
            typed,
            &filter::temporal::session_of(Some(controls)),
        )?,
        Value::Json(value) => json::retained_bytes(value)?,
        value => value_clone_bytes(value)?,
    };
    add(mul(bytes, 8)?, size_of::<serde_json::Value>())
}

#[cfg(test)]
thread_local! { static AFTER_PREPARED: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
thread_local! {
    static AT_REWRITE: std::cell::Cell<(usize,usize,usize)> = const { std::cell::Cell::new((0,0,0)) };
    static BEFORE_REWRITE: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
    static AFTER_INBOUND_CHILD: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
#[path = "schema_using_tests.rs"]
mod tests;
