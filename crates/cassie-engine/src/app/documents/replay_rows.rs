//! The checks `INSERT` makes, for the rows a projection replay batch writes.

use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_runtime::CassieError;
use cassie_storage::adapter::DocumentWriteOp;

use super::{canonical_values, payload_keys};
use crate::app::domain_enforcement::constant_default_json;
use crate::app::foreign_key_checks::ForeignKeyReferences;
use crate::app::{Cassie, CassieSession, FieldConstraint, TransactionRowChange};
use crate::midge::adapter::PublicationControlScope;
use crate::types::composite::RECORD_STORAGE_KEY;
use crate::types::{DataType, SqlArray};

/// The write that fails a replay batch and what `INSERT` says about its row.
pub(crate) struct RefusedWrite {
    pub(crate) index: usize,
    pub(crate) error: CassieError,
}

/// The replayed table, read once for the whole batch.
struct ReplayTable {
    schema: CollectionSchema,
    constraints: Vec<FieldConstraint>,
}

impl Cassie {
    /// Prepares the rows a replay batch writes to `projection` as `INSERT`
    /// prepares them, except that only constant defaults fill a column the
    /// payload lacks. Returns the write that refuses the batch, if any.
    ///
    /// The caller holds the write gates, so the rows a foreign key refers to
    /// cannot change before the batch commits. Unique keys are left to the
    /// storage write.
    ///
    /// # Errors
    ///
    /// Returns an error when the batch is canceled or storage fails.
    pub(crate) fn check_replayed_rows(
        &self,
        projection: &str,
        writes: &mut [DocumentWriteOp],
    ) -> Result<Option<RefusedWrite>, CassieError> {
        let name = self.midge.canonical_collection_name(projection);
        let Some(table) = self.replay_table(name)? else {
            return Ok(None);
        };
        for (index, write) in writes.iter_mut().enumerate() {
            PublicationControlScope::check_current()?;
            if let DocumentWriteOp::Put { payload, .. } = write {
                if let Err(error) = self.prepare_replayed_row(&table, payload) {
                    return refused(index, error);
                }
            }
        }
        self.check_replayed_references(&table, writes)
    }

    /// The catalog knows no table before the startup, so its declaration is read
    /// from storage then. Foreign keys are not checked in that case.
    fn replay_table(&self, name: String) -> Result<Option<ReplayTable>, CassieError> {
        if let Some(schema) = self.catalog.get_schema(&name) {
            return Ok(Some(ReplayTable {
                constraints: self.catalog.get_constraints(&schema.collection),
                schema,
            }));
        }
        let Some(schema) = self.midge.collection_schema(&name) else {
            return Ok(None);
        };
        let constraints = self.midge.load_constraints(&name)?;
        let fields = schema
            .fields
            .into_iter()
            .map(|field| FieldMeta::declared(field.name, field.data_type, true, Some(1.0)));
        Ok(Some(ReplayTable {
            constraints: crate::catalog::constraints::attach_storage_constraints(constraints),
            schema: CollectionSchema {
                fields: fields.collect(),
                collection: name,
            },
        }))
    }

    fn prepare_replayed_row(
        &self,
        table: &ReplayTable,
        payload: &mut serde_json::Value,
    ) -> Result<(), CassieError> {
        let ReplayTable {
            schema,
            constraints,
        } = table;
        let name = schema.collection.as_str();
        payload_keys::normalize_payload_keys(name, &schema.fields, payload)?;
        if let Some(object) = payload.as_object_mut() {
            self.fill_constant_defaults(table, object);
        }
        canonical_values::canonicalize_typed_values(&schema.fields, payload);
        Self::fill_generated_columns(schema, constraints, payload)?;
        for field in &schema.fields {
            if let Some(value) = payload.get_mut(&field.name) {
                write_arrays_as_insert_does(&field.data_type, value);
            }
        }
        Self::validate_payload_schema(name, schema, payload)
            .map_err(|error| with_vector_length(error, &schema.fields, payload))?;
        self.validate_domain_columns(None, name, schema, payload, None)?;
        Self::validate_row_constraints_in(Some(schema), name, payload, constraints)
    }

    /// Fills the columns a payload lacks from constant `DEFAULT` values. A sequence or
    /// clock DEFAULT is the event handler's to resolve, because it would store
    /// another value each time the event is replayed.
    fn fill_constant_defaults(
        &self,
        table: &ReplayTable,
        object: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        for constraint in &table.constraints {
            if constraint.default_sequence.is_some() || object.contains_key(&constraint.field) {
                continue;
            }
            let json = table
                .schema
                .fields
                .iter()
                .find(|field| field.name == constraint.field)
                .and_then(|field| {
                    crate::catalog::column_defaults::json_default(constraint, &field.data_type)
                });
            match json {
                Some(cassie_sql::default_expression::JsonNullDefault::Sql) => {}
                Some(cassie_sql::default_expression::JsonNullDefault::Document) => {
                    object.insert(constraint.field.clone(), serde_json::Value::Null);
                }
                None => {
                    if let Some(value) = &constraint.default_value {
                        object.insert(constraint.field.clone(), value.clone());
                    }
                }
            }
        }
        let domain_columns = table
            .schema
            .fields
            .iter()
            .filter(|field| field.domain.is_some());
        for field in domain_columns {
            // A column's own DEFAULT hides the one of its domain.
            let hidden = table.constraints.iter().any(|constraint| {
                constraint.field == field.name
                    && (constraint.default_sequence.is_some()
                        || constraint.default_expression.is_some())
            });
            if !hidden {
                self.fill_domain_default(field, object, constant_default_json);
            }
        }
    }

    /// Checks foreign keys against the rows the whole batch leaves, by staging
    /// them as a transaction would and running its checks. Nothing staged here
    /// is published.
    fn check_replayed_references(
        &self,
        table: &ReplayTable,
        writes: &[DocumentWriteOp],
    ) -> Result<Option<RefusedWrite>, CassieError> {
        let name = table.schema.collection.as_str();
        // A list of one means that no foreign key involves the table.
        if self.referential_write_collections(name).len() == 1 {
            return Ok(None);
        }
        let batch = CassieSession::new("root".to_string(), None).fork_statement_batch()?;
        let session = batch.session();
        for write in writes {
            PublicationControlScope::check_current()?;
            match write {
                DocumentWriteOp::Put { id, payload } => {
                    session.stage_document_write(name, id.clone(), payload.clone())?;
                }
                DocumentWriteOp::Delete { id } => {
                    session.stage_document_delete(name, id.clone())?;
                }
            }
        }
        if let Err(error) = self.validate_staged_foreign_keys(session) {
            return self.orphaned_write(table, session, writes, error);
        }
        if let Err(error) = self.validate_staged_parent_references(session) {
            return self.removing_write(name, session, writes, error);
        }
        Ok(None)
    }

    /// The event that wrote a row whose referenced row is missing.
    fn orphaned_write(
        &self,
        table: &ReplayTable,
        session: &CassieSession,
        writes: &[DocumentWriteOp],
        error: CassieError,
    ) -> Result<Option<RefusedWrite>, CassieError> {
        let name = table.schema.collection.as_str();
        for write in writes {
            let id = written_id(write);
            let Some(TransactionRowChange::Upsert(payload)) = session.document_change(name, id)
            else {
                continue;
            };
            let mut references = ForeignKeyReferences::default();
            references.collect(
                name,
                &table.constraints,
                &payload.unpack(),
                Some(&table.schema),
            )?;
            if let Err(error) =
                self.validate_foreign_key_references(Some(session), name, &references)
            {
                return refused(last_write_of(writes, id), error);
            }
        }
        refused(writes.len().saturating_sub(1), error)
    }

    /// The event that removed a key which other rows still refer to.
    fn removing_write(
        &self,
        name: &str,
        session: &CassieSession,
        writes: &[DocumentWriteOp],
        error: CassieError,
    ) -> Result<Option<RefusedWrite>, CassieError> {
        for write in writes {
            let id = written_id(write);
            if let Err(error) = self.validate_staged_parent_rows(session, name, Some(id)) {
                return refused(last_write_of(writes, id), error);
            }
        }
        refused(writes.len().saturating_sub(1), error)
    }
}

/// Rewrites arrays that a payload spells as nested JSON, with enum members as
/// labels, to the form `INSERT` hands to its checks and to storage. The row
/// encoder stores both forms alike. An array that it cannot read stays as it
/// is, and the checks refuse it.
fn write_arrays_as_insert_does(data_type: &DataType, value: &mut serde_json::Value) {
    match data_type {
        DataType::Array(inner) => {
            // Records hold arrays of their own.
            if matches!(**inner, DataType::Composite(_)) {
                for element in value.as_array_mut().into_iter().flatten() {
                    write_arrays_as_insert_does(inner, element);
                }
            }
            if value.is_array() {
                if let Ok(array) = SqlArray::from_nested_json_typed(value, inner) {
                    *value = array.to_storage_json();
                }
            }
        }
        DataType::Domain(domain) => write_arrays_as_insert_does(&domain.base, value),
        DataType::Composite(descriptor) => {
            let slots = value
                .get_mut(RECORD_STORAGE_KEY)
                .and_then(|record| record.get_mut("fields"))
                .and_then(serde_json::Value::as_array_mut);
            let Some(slots) = slots else {
                return;
            };
            for (field, slot) in descriptor
                .fields
                .iter()
                .zip(descriptor.physical_positions())
            {
                if let Some(value) = slots.get_mut(slot) {
                    write_arrays_as_insert_does(&field.data_type, value);
                }
            }
        }
        _ => {}
    }
}

/// A row's fault refuses the batch. Cancellation and storage failures are not
/// the batch's, so they leave the projection as it is.
fn refused(index: usize, error: CassieError) -> Result<Option<RefusedWrite>, CassieError> {
    match error {
        CassieError::QueryCanceled
        | CassieError::DeadlineExceeded
        | CassieError::RestDeadlineExceeded
        | CassieError::Storage(_)
        | CassieError::StorageBootstrap(_)
        | CassieError::StorageMissingFamily(_)
        | CassieError::StorageRetryable(_) => Err(error),
        error => Ok(Some(RefusedWrite { index, error })),
    }
}

/// Adds the length a refused vector had, which replay reports.
fn with_vector_length(
    error: CassieError,
    fields: &[FieldMeta],
    payload: &serde_json::Value,
) -> CassieError {
    match error {
        CassieError::InvalidVector(message) => {
            let length = fields.iter().find_map(|field| {
                let DataType::Vector(Some(dimensions)) = field.data_type else {
                    return None;
                };
                let length = payload.get(&field.name)?.as_array()?.len();
                let named = message.contains(&format!("'{}'", field.name));
                (named && length != dimensions).then_some(length)
            });
            CassieError::InvalidVector(match length {
                Some(length) => format!("{message} but got {length}"),
                None => message,
            })
        }
        error => error,
    }
}

fn written_id(write: &DocumentWriteOp) -> &str {
    match write {
        DocumentWriteOp::Put { id, .. } | DocumentWriteOp::Delete { id } => id,
    }
}

fn last_write_of(writes: &[DocumentWriteOp], id: &str) -> usize {
    writes
        .iter()
        .rposition(|write| written_id(write) == id)
        .unwrap_or_default()
}
