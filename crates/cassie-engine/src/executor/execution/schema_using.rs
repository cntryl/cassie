//! Controlled preparation for the existing row-authoritative USING rewrite.
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;

use super::refresh_table_cardinality_stats;
use crate::app::{Cassie, CassieSession, TransactionRowChange};
use crate::catalog::IndexMeta;
use crate::executor::batch::BatchRow;
use crate::executor::filter::{self, EvaluationMemory};
use crate::executor::{scan, QueryError};
use crate::sql::ast::{AlterTableOperation, Expr};
use crate::sql::binder::{assignment_casts, IndexDefinition};
use crate::types::{DataType, Value};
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

pub(super) use constraints::comparable_foreign_keys;

/// Rows with their ids, converted and ready to be stored.
type Prepared = AccountedVec<(String, serde_json::Value)>;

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
        let mut schema = self
            .cassie
            .catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let mut constraints = self.cassie.catalog.get_constraints(table);
        let mut prepared = Vec::new();
        let mut preserved = std::collections::BTreeMap::new();
        let mut preview_defaults = std::collections::BTreeMap::new();
        let mut deferred_defaults = std::collections::BTreeSet::new();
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
                };
                self.validate_preview(
                    table,
                    &using,
                    &schema,
                    &constraints,
                    &preserved,
                    &preview_defaults,
                    &deferred_defaults,
                )?;
                Self::remember_prepared_field(&mut preserved, table, &using);
                if let Some(column) = schema.fields.iter_mut().find(|column| {
                    crate::sql::ColumnIdentifierPath::same_stored_field(&column.name, field)
                }) {
                    column.data_type.clone_from(data_type);
                }
                prepared.push(using);
            } else {
                Self::preview_operation(
                    self.cassie,
                    table,
                    operation,
                    &mut schema,
                    &mut constraints,
                    &mut preview_defaults,
                    &mut deferred_defaults,
                )?;
            }
        }
        self.validate_final_preview(
            table,
            &schema,
            &constraints,
            &preserved,
            &preview_defaults,
            &deferred_defaults,
        )?;
        Ok(prepared)
    }

    fn validate_final_preview(
        &self,
        table: &str,
        schema: &CollectionSchema,
        constraints: &[crate::catalog::FieldConstraint],
        preserved: &std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<(String, String), serde_json::Value>,
        >,
        preview_defaults: &std::collections::BTreeMap<String, serde_json::Value>,
        deferred_defaults: &std::collections::BTreeSet<String>,
    ) -> Result<(), QueryError> {
        let rows = self
            .cassie
            .scan_documents_batched_for_session(self.session, table, 1024)
            .map_err(QueryError::from)?;
        let mut references = crate::app::foreign_key_checks::ForeignKeyReferences::default();
        let mut payloads = Vec::new();
        for document in rows.into_iter().flatten() {
            let mut payload = document.payload;
            preserve_fields(&mut payload, table, &document.id, preserved);
            Self::apply_preview_defaults(&mut payload, preview_defaults);
            if !deferred_defaults
                .iter()
                .any(|field| payload.get(field).is_none())
            {
                Cassie::validate_row_constraints_in(Some(schema), table, &payload, constraints)?;
            }
            references.collect(table, constraints, &payload, Some(schema))?;
            payloads.push(payload);
        }
        self.cassie
            .validate_foreign_key_references_with_rows(
                self.session,
                table,
                &references,
                &payloads
                    .iter()
                    .map(|payload| (table.to_owned(), payload.clone()))
                    .collect::<Vec<_>>(),
                Some(schema),
            )
            .map_err(QueryError::from)
    }

    fn validate_preview(
        &self,
        table: &str,
        prepared: &PreparedUsing,
        schema: &CollectionSchema,
        constraints: &[crate::catalog::FieldConstraint],
        preserved: &std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<(String, String), serde_json::Value>,
        >,
        preview_defaults: &std::collections::BTreeMap<String, serde_json::Value>,
        deferred_defaults: &std::collections::BTreeSet<String>,
    ) -> Result<(), QueryError> {
        let mut final_schema = schema.clone();
        if let Some(column) = final_schema.fields.iter_mut().find(|column| {
            crate::sql::ColumnIdentifierPath::same_stored_field(&column.name, &prepared.field)
        }) {
            column.data_type.clone_from(&prepared.data_type);
        }
        let mut rows = Vec::new();
        let preview_changes = self
            .session
            .map(|session| session.staged_write_snapshot(table));
        for (id, payload) in prepared.stored.as_slice() {
            if preview_changes
                .as_ref()
                .is_some_and(|changes| changes.ordered_changes().contains_key(id))
            {
                continue;
            }
            let mut payload = payload.clone();
            preserve_fields(&mut payload, table, id, preserved);
            Self::apply_preview_defaults(&mut payload, preview_defaults);
            if !deferred_defaults
                .iter()
                .any(|field| payload.get(field).is_none())
            {
                rows.push(payload);
            }
        }
        for (collection, changes) in &prepared.staged {
            for (id, payload) in changes.as_slice() {
                let mut payload = payload.clone();
                preserve_fields(&mut payload, collection, id, preserved);
                Self::apply_preview_defaults(&mut payload, preview_defaults);
                if !deferred_defaults
                    .iter()
                    .any(|field| payload.get(field).is_none())
                {
                    rows.push(payload);
                }
            }
        }
        let mut references = crate::app::foreign_key_checks::ForeignKeyReferences::default();
        for payload in &rows {
            Cassie::validate_row_constraints_in(Some(&final_schema), table, payload, constraints)?;
            references.collect(table, constraints, payload, Some(&final_schema))?;
        }
        self.cassie
            .validate_foreign_key_references_with_rows(
                self.session,
                table,
                &references,
                &rows
                    .iter()
                    .map(|payload| (table.to_owned(), payload.clone()))
                    .collect::<Vec<_>>(),
                Some(&final_schema),
            )
            .map_err(QueryError::from)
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
        let rows = scan::RowTemplate::whole(Some(&schema));
        let rows_memory = self.controls.reserve_query_memory(rows.shared_bytes()?)?;
        let retyped = self.retyped(table, &schema, field, data_type)?;
        Ok(Rewrite {
            table,
            field,
            data_type,
            expression,
            schema,
            rows,
            retyped,
            _schema_memory: schema_memory,
            _rows_memory: rows_memory,
        })
    }

    fn preview_operation(
        cassie: &Cassie,
        table: &str,
        operation: &AlterTableOperation,
        schema: &mut CollectionSchema,
        constraints: &mut Vec<crate::catalog::FieldConstraint>,
        preview_defaults: &mut std::collections::BTreeMap<String, serde_json::Value>,
        deferred_defaults: &mut std::collections::BTreeSet<String>,
    ) -> Result<(), QueryError> {
        match operation {
            AlterTableOperation::AddColumn {
                field,
                data_type,
                constraints: additions,
                ..
            } => {
                let mut additions = additions.to_vec();
                super::schema_constraint_helpers::name_constraints(
                    table,
                    constraints,
                    &mut additions,
                )?;
                super::schema_constraint_helpers::reject_constraint_relation_name_collisions(
                    cassie,
                    table,
                    constraints,
                    &additions,
                )?;
                schema.fields.push(cassie_catalog::FieldMeta::declared(
                    field.clone(),
                    data_type.clone(),
                    false,
                    None,
                ));
                crate::catalog::merge_constraint_set(constraints, additions.iter().cloned());
                if additions.iter().any(|constraint| {
                    constraint.field.as_str() == field.as_str()
                        && (constraint.default_sequence.is_some()
                            || constraint.default_expression.is_some())
                }) {
                    deferred_defaults.insert(field.clone());
                }
                if let Some(value) = additions
                    .iter()
                    .find(|constraint| constraint.field.as_str() == field.as_str())
                    .and_then(|constraint| constraint.default_value.clone())
                {
                    preview_defaults.insert(field.clone(), value);
                }
            }
            AlterTableOperation::AddConstraint {
                constraints: additions,
            } => {
                let mut additions = additions.to_vec();
                super::schema_constraint_helpers::name_composite_primary_key(table, &mut additions);
                super::schema_constraint_helpers::name_constraints(
                    table,
                    constraints,
                    &mut additions,
                )?;
                super::schema_constraint_helpers::reject_constraint_relation_name_collisions(
                    cassie,
                    table,
                    constraints,
                    &additions,
                )?;
                crate::catalog::merge_constraint_set(constraints, additions);
            }
            AlterTableOperation::DropConstraint { name, if_exists } => {
                if let Ok(Some(plan)) = cassie_ddl::constraint_lifecycle::plan_constraint_drop(
                    table,
                    constraints.clone(),
                    name,
                    *if_exists,
                ) {
                    *constraints = plan.remaining_constraints;
                }
            }
            AlterTableOperation::DropColumn { field, .. } => {
                schema.fields.retain(|column| {
                    !crate::sql::ColumnIdentifierPath::same_stored_field(&column.name, field)
                });
                cassie_ddl::constraint_lifecycle::drop_column_constraints(field, constraints);
                deferred_defaults.retain(|column| {
                    !crate::sql::ColumnIdentifierPath::same_stored_field(column, field)
                });
                preview_defaults.remove(field);
            }

            AlterTableOperation::AlterColumnSetNotNull { field } => {
                cassie_ddl::lifecycle::field_constraint_set::mutate_field_constraint(
                    constraints,
                    field,
                    |constraint| {
                        constraint.not_null = true;
                        constraint.not_null_ownership =
                            constraint.not_null_ownership.with_explicit();
                    },
                );
            }
            AlterTableOperation::AlterColumnDropNotNull { field } => {
                cassie_ddl::lifecycle::field_constraint_set::mutate_field_constraint(
                    constraints,
                    field,
                    |constraint| {
                        constraint.not_null = false;
                        constraint.not_null_ownership = crate::catalog::NotNullOwnership::None;
                    },
                );
            }
            _ => {}
        }
        Ok(())
    }

    fn remember_prepared_field(
        preserved: &mut std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<(String, String), serde_json::Value>,
        >,
        table: &str,
        prepared: &PreparedUsing,
    ) {
        remember_field(
            preserved,
            &prepared.field,
            table,
            prepared
                .stored
                .as_slice()
                .iter()
                .map(|(id, payload)| (id.as_str(), payload)),
        );
        for (collection, rows) in &prepared.staged {
            remember_field(
                preserved,
                &prepared.field,
                collection,
                rows.as_slice()
                    .iter()
                    .map(|(id, payload)| (id.as_str(), payload)),
            );
        }
    }

    fn apply_preview_defaults(
        payload: &mut serde_json::Value,
        defaults: &std::collections::BTreeMap<String, serde_json::Value>,
    ) {
        let Some(object) = payload.as_object_mut() else {
            return;
        };
        for (field, value) in defaults {
            object.entry(field.clone()).or_insert_with(|| value.clone());
        }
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
                    payload: payload.clone(),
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
        let expression_memory = self.controls.reserve_query_memory(
            crate::executor::execution::source::source_set_function::argument_scratch(
                expression,
                &[],
                row,
            )?,
        )?;
        let memory = EvaluationMemory::new(self.controls)?;
        let functions = std::collections::HashMap::new();
        let value = filter::evaluate_source_argument(
            row,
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
        preserved: &std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<(String, String), serde_json::Value>,
        >,
    ) -> Result<(), QueryError> {
        let Some(session) = self.session else {
            return Ok(());
        };
        for (collection, rows) in staged {
            let (rows, _memory) = rows.into_parts();
            for (id, mut payload) in rows {
                preserve_fields(&mut payload, &collection, &id, preserved);
                payload =
                    self.overlay_latest_payload(&collection, &id, field, &payload, preserved)?;
                session.stage_document_write(&collection, id, payload)?;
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
        };
        self.apply_prepared(table, prepared, &mut std::collections::BTreeMap::new())
    }

    pub(super) fn apply_prepared(
        &self,
        table: &str,
        prepared: PreparedUsing,
        preserved: &mut std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<(String, String), serde_json::Value>,
        >,
    ) -> Result<(), QueryError> {
        let PreparedUsing {
            field,
            data_type,
            stored,
            staged,
        } = prepared;
        let default_change = self.default_change(table, &field, &data_type)?;
        let (mut prepared, prepared_memory) = stored.into_parts();
        for (id, payload) in &mut prepared {
            preserve_fields(payload, table, id, preserved);
            *payload = self.overlay_latest_payload(table, id, &field, payload, preserved)?;
        }
        remember_field(
            preserved,
            &field,
            table,
            prepared.iter().map(|(id, payload)| (id.as_str(), payload)),
        );
        for (collection, rows) in &staged {
            remember_field(
                preserved,
                &field,
                collection,
                rows.as_slice()
                    .iter()
                    .map(|(id, payload)| (id.as_str(), payload)),
            );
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
        let mut final_rows = std::collections::BTreeMap::new();
        for (id, payload) in &writes {
            let id = id.clone().expect("prepared rewrite ID");
            if self
                .cassie
                .get_document_for_session(self.session, table, &id)
                .map_err(QueryError::from)?
                .is_some()
            {
                final_rows.insert((table.to_owned(), id), payload.clone());
            }
        }
        for (collection, rows) in &staged {
            for (id, payload) in rows.as_slice() {
                let mut payload = payload.clone();
                preserve_fields(&mut payload, collection, id, preserved);
                payload =
                    self.overlay_latest_payload(collection, id, &field, &payload, preserved)?;
                final_rows.insert((collection.clone(), id.clone()), payload);
            }
        }
        let final_payloads = final_rows.into_values().collect::<Vec<_>>();
        let latest_schema = self
            .cassie
            .catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let latest_retyped = self.retyped(table, &latest_schema, &field, &data_type)?;
        let latest_constraints = self.cassie.catalog.get_constraints(table);
        for payload in final_payloads.iter() {
            Cassie::validate_row_constraints_in(
                Some(&latest_retyped.schema),
                table,
                payload,
                &latest_constraints,
            )?;
        }
        let payloads = final_payloads.iter();
        let indexes = self.indexes_with_type(table, &field, &data_type, &payloads)?;
        let mut references = crate::app::foreign_key_checks::ForeignKeyReferences::default();
        for payload in final_payloads.iter() {
            references.collect(
                table,
                &latest_constraints,
                payload,
                Some(&latest_retyped.schema),
            )?;
        }
        self.cassie.validate_foreign_key_references_with_rows(
            self.session,
            table,
            &references,
            &final_payloads
                .iter()
                .map(|payload| (table.to_owned(), payload.clone()))
                .collect::<Vec<_>>(),
            Some(&latest_retyped.schema),
        )?;
        for index in indexes.iter().filter(|index| index.unique) {
            let definition = self
                .cassie
                .index_key_definition_with_type(table, index, &field, &data_type)?;
            let mut keys = Vec::new();
            for payload in final_payloads.iter() {
                let Some(key) = definition.key_of(payload)? else {
                    continue;
                };
                if keys.contains(&key) {
                    let details = index.unique_violation_details(table);
                    return Err(CassieError::UniqueViolation {
                        table: details.table,
                        column: details.column,
                        constraint: details.constraint,
                    }
                    .into());
                }
                keys.push(key);
            }
        }
        self.controls.check_interruption()?;
        for (id, _) in &writes {
            self.cassie
                .midge
                .delete_document(table, id.as_deref().expect("prepared rewrite ID"))?;
        }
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
            .set_collection_field_type(table, &field, data_type.clone());
        // The column has the new type itself, without the old type's domain.
        self.cassie
            .catalog
            .clear_collection_field_domain(table, &field);
        self.publish_checks(table, &field, &latest_retyped)?;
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

    fn overlay_latest_payload(
        &self,
        collection: &str,
        id: &str,
        field: &str,
        converted: &serde_json::Value,
        preserved: &std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<(String, String), serde_json::Value>,
        >,
    ) -> Result<serde_json::Value, QueryError> {
        let Some(latest) = self
            .cassie
            .get_document_for_session(self.session, collection, id)
            .map_err(QueryError::from)?
        else {
            return Ok(converted.clone());
        };
        let mut payload = latest.payload;
        preserve_fields(&mut payload, collection, id, preserved);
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

fn preserve_fields(
    payload: &mut serde_json::Value,
    collection: &str,
    id: &str,
    preserved: &std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<(String, String), serde_json::Value>,
    >,
) {
    let Some(object) = payload.as_object_mut() else {
        return;
    };
    for (field, rows) in preserved {
        if let Some(value) = rows.get(&(collection.to_owned(), id.to_owned())) {
            object.insert(field.clone(), value.clone());
        }
    }
}

fn remember_field<'a>(
    preserved: &mut std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<(String, String), serde_json::Value>,
    >,
    field: &str,
    collection: &str,
    rows: impl Iterator<Item = (&'a str, &'a serde_json::Value)>,
) {
    let values = preserved.entry(field.to_owned()).or_default();
    for (id, payload) in rows {
        if let Some(value) = payload.get(field) {
            values.insert((collection.to_owned(), id.to_owned()), value.clone());
        }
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
                stored.data_type.clone_from(data_type);
            }
        }
        let context = self.cassie.binding_context_for_session(self.session);
        for index in &mut indexes {
            *index = IndexDefinition::with_types(index, &schema, &altered, catalog, &context)?;
            let keys = self
                .cassie
                .index_key_definition_with_type(table, index, field, data_type)?;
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
}

#[cfg(test)]
#[path = "schema_using_tests.rs"]
mod tests;
