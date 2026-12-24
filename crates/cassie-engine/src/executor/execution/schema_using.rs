//! Controlled preparation for the existing row-authoritative USING rewrite.
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;

use super::refresh_table_cardinality_stats;
use crate::app::{Cassie, CassieSession};
use crate::catalog::IndexMeta;
use crate::executor::filter::{self, EvaluationMemory};
use crate::executor::{scan, QueryError};
use crate::sql::ast::{AlterTableOperation, Expr};
use crate::sql::binder::{assignment_casts, IndexDefinition};
use crate::types::{DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::accounted::{json, AccountedVec};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{DocumentRef, RowDecode};

#[path = "schema_using_default.rs"]
mod default_change;

pub(super) struct Context<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) controls: &'a QueryExecutionControls,
}

impl Context<'_> {
    pub(super) fn preflight(
        &self,
        table: &str,
        operations: &[AlterTableOperation],
    ) -> Result<(), QueryError> {
        for operation in operations {
            if let AlterTableOperation::AlterColumnType {
                field,
                data_type,
                using,
            } = operation
            {
                self.evaluate(table, field, data_type, using)?;
            }
        }
        Ok(())
    }

    fn evaluate(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        expression: &Expr,
    ) -> Result<AccountedVec<(String, serde_json::Value)>, QueryError> {
        self.controls.check_interruption()?;
        let (schema, _schema_memory) = self
            .cassie
            .catalog
            .clone_schema_with_controls(table, self.controls)?;
        let schema = schema.ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let functions = std::collections::HashMap::new();
        let mut prepared = AccountedVec::try_new(self.controls)?;
        let rows = scan::RowTemplate::whole(Some(&schema));
        let _rows_memory = self.controls.reserve_query_memory(rows.shared_bytes()?)?;
        self.cassie.midge.scan_rows_until_with_traversal(
            table,
            RowDecode::Full,
            cassie_storage::adapter::RowTraversal::CompleteSource,
            &self.controls.storage_request(),
            |document| {
                let _row_memory = self
                    .controls
                    .reserve_query_memory(row_bytes(&document, &schema)?)?;
                let row = rows.document_row(&document);
                let row = scan::hydrate_character_arrays(row, self.controls)?;
                let _expression_memory = self.controls.reserve_query_memory(
                    crate::executor::execution::source::source_set_function::argument_scratch(
                        expression,
                        &[],
                        &row,
                    )?,
                )?;
                let memory = EvaluationMemory::new(self.controls)?;
                let value = filter::evaluate_source_argument(
                    &row,
                    expression,
                    &[],
                    &functions,
                    self.session,
                    self.controls,
                    &memory,
                )?;
                let bytes = mul(
                    add(
                        add(
                            json::retained_bytes(&document.payload)?,
                            json_value_bytes(&value, self.controls)?,
                        )?,
                        add(document.id.capacity(), add(field.len(), 1024)?)?,
                    )?,
                    4,
                )?;
                prepared.try_push_with_result(bytes, || {
                    // Store through the same column assignment INSERT uses, so a
                    // JSON/JSONB text result becomes a document, not a string.
                    // SQL NULL in a JSON column is an absent member, never JSON null.
                    let sql_null_json = matches!(data_type, DataType::Json | DataType::Jsonb)
                        && matches!(value, Value::Null);
                    // A character array takes its lengths as an assignment
                    // applies them: trailing spaces may go, nothing else.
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
                    // Reject a result the target column cannot store before the
                    // rewrite deletes or retypes anything.
                    if assignment_casts::has_modifier(data_type) {
                        Cassie::validate_value_against_data_type(field, data_type, &value)?;
                    }
                    crate::midge::row_blob::encode_compact_value(data_type, &value)?;
                    let mut payload = document.payload;
                    let object = payload.as_object_mut().ok_or_else(|| {
                        CassieError::from(QueryError::General(format!(
                            "row in '{table}' is not an object"
                        )))
                    })?;
                    if sql_null_json {
                        object.remove(field);
                    } else {
                        object.insert(field.to_owned(), value);
                    }
                    Ok((document.id, payload))
                })?;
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

    pub(super) fn apply(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        using: &Expr,
    ) -> Result<(), QueryError> {
        let default_change = self.default_change(table, field, data_type)?;
        let prepared = self.evaluate(table, field, data_type, using)?;
        let (prepared, prepared_memory) = prepared.into_parts();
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
        let indexes = self.indexes_with_type(table, field, data_type, &writes)?;
        self.controls.check_interruption()?;
        for (id, _) in &writes {
            self.cassie
                .midge
                .delete_document(table, id.as_deref().expect("prepared rewrite ID"))?;
        }
        self.cassie.midge.alter_collection_column_type(
            table,
            field,
            data_type.clone(),
            &indexes,
        )?;
        if !writes.is_empty() {
            self.cassie.midge.put_documents(table, writes)?;
        }
        self.cassie
            .catalog
            .set_collection_field_type(table, field, data_type.clone());
        // The column has the new type itself, without the old type's domain.
        self.cassie
            .catalog
            .clear_collection_field_domain(table, field);
        self.publish_default(table, field, default_change)?;
        for index in indexes {
            self.cassie.catalog.register_index(index);
        }
        // PostgreSQL resets the strategy to the new type's default and clears
        // the compression method whenever the column type is replaced.
        super::super::column_storage_command::reset_column_storage(self.cassie, table, field)?;
        self.cassie.bump_schema_epoch_and_invalidate_query_cache()?;
        drop(write_memory);
        drop(prepared_memory);
        refresh_table_cardinality_stats(self.cassie, table)
    }
}

impl Context<'_> {
    /// The evaluated indexes of `table` as they compute their keys from the new
    /// type of `field`. Fails, while the rows still have their old values, for a
    /// type that an index refuses and for a new value without a key.
    fn indexes_with_type(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        rows: &[(Option<String>, serde_json::Value)],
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
                stored.data_type.clone_from(data_type);
            }
        }
        let context = self.cassie.binding_context_for_session(self.session);
        for index in &mut indexes {
            *index = IndexDefinition::with_types(index, &schema, &altered, catalog, &context)?;
            let keys = self
                .cassie
                .index_key_definition_with_type(table, index, field, data_type)?;
            for (_, payload) in rows {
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
}

#[cfg(test)]
#[path = "schema_using_tests.rs"]
mod tests;
