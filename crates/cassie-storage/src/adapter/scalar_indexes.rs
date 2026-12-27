use super::StorageValueHooks;
use super::{
    check_document_write_failure_point, key_encoding, CassieError, DataType,
    DocumentWriteFailurePoint, Midge, RowDecode, RowSchema,
};
use crate::{ScalarExpressionEvaluationError, ScalarExpressionEvaluator, StoredRow};
use cassie_core::catalog::declarations::IndexKind;
use cassie_core::types::{self, Value};
use cassie_sql::catalog_declarations::IndexMeta;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

mod build_write;
mod codec;
mod date_keys;
mod domain_keys;
mod outdated;
mod typed_keys;
pub(super) use domain_keys::base_keys_by_number;
mod jsonb_keys;
pub use jsonb_keys::exact_jsonb_index_key;
pub(super) use jsonb_keys::is_jsonb_field;
mod probe_cache;
mod reservation_owner;
mod scan;
pub use scan::PreparedScalarIndexScan;
mod staged;
pub use staged::{StagedIndexRow, StagedIndexRows};

use self::codec::encode_covering_fields;

#[derive(Debug, Clone)]
pub struct ScalarIndexBound {
    pub value: serde_json::Value,
    pub inclusive: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ScalarIndexScanRequest {
    pub equality_prefix: Vec<serde_json::Value>,
    pub lower_bound: Option<ScalarIndexBound>,
    pub upper_bound: Option<ScalarIndexBound>,
    pub reverse: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ScalarIndexScanHit {
    pub id: String,
    pub fields: serde_json::Map<String, serde_json::Value>,
}

type EvaluateScalarExpression = fn(&str, &str, StoredRow<'_>) -> Result<Value, CassieError>;

struct ScalarExpressionHook<'a> {
    index_name: &'a str,
    evaluate: EvaluateScalarExpression,
    is_jsonb: fn(&str, &RowSchema) -> Result<bool, CassieError>,
}

impl ScalarExpressionEvaluator for ScalarExpressionHook<'_> {
    type Error = CassieError;

    fn is_jsonb(&self, raw: &str, schema: &RowSchema) -> Result<bool, CassieError> {
        (self.is_jsonb)(raw, schema)
    }

    fn evaluate(&self, stored_expression: &str, row: StoredRow<'_>) -> Result<Value, CassieError> {
        (self.evaluate)(self.index_name, stored_expression, row)
    }
}

pub(super) fn scalar_expression_evaluator<'a>(
    index_name: &'a str,
    hooks: &StorageValueHooks,
) -> impl ScalarExpressionEvaluator<Error = CassieError> + 'a {
    ScalarExpressionHook {
        index_name,
        evaluate: hooks.evaluate_scalar_expression,
        is_jsonb: hooks.scalar_expression_is_jsonb,
    }
}

impl From<ScalarExpressionEvaluationError<CassieError>> for CassieError {
    fn from(error: ScalarExpressionEvaluationError<CassieError>) -> Self {
        match error {
            ScalarExpressionEvaluationError::Evaluation(error) => error,
            ScalarExpressionEvaluationError::UnsupportedValue(message) => {
                Self::UnsupportedIndexValue(message)
            }
        }
    }
}

pub(super) fn unique_index_violation(index: &IndexMeta, collection: &str) -> CassieError {
    let details = index.unique_violation_details(collection);
    CassieError::UniqueViolation {
        table: details.table,
        column: details.column,
        constraint: details.constraint,
        detail: None,
    }
}

type ScalarIndexEntry = (Vec<u8>, Vec<u8>);
const SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE: usize = 5_000;
const SCALAR_INDEX_FLUSH_INTERVAL_BATCHES: usize = 8;

fn scalar_index_build_ranges(item_count: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
    (0..item_count)
        .step_by(SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE)
        .map(move |start| {
            start
                ..start
                    .saturating_add(SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE)
                    .min(item_count)
        })
}

fn should_flush_scalar_index_batch(batch_number: usize, batch_count: usize) -> bool {
    batch_number.is_multiple_of(SCALAR_INDEX_FLUSH_INTERVAL_BATCHES) || batch_number == batch_count
}

impl Midge {
    pub(crate) fn sync_scalar_indexes_for_document(
        tx: &mut crate::adapter::AdapterTransaction,
        id: &str,
        old_payload: Option<&serde_json::Value>,
        new_payload: Option<&serde_json::Value>,
        indexes: &[IndexMeta],
        row_schema: &RowSchema,
    ) -> Result<(usize, usize), CassieError> {
        let mut deletes = 0usize;
        let mut puts = 0usize;

        for index in indexes {
            let old_entry = match old_payload {
                Some(payload) => {
                    Self::scalar_index_entry(index, id, payload, row_schema, tx.value_hooks())?
                }
                None => None,
            };
            let new_entry = match new_payload {
                Some(payload) => {
                    Self::scalar_index_entry(index, id, payload, row_schema, tx.value_hooks())?
                }
                None => None,
            };

            match (old_entry.as_ref(), new_entry.as_ref()) {
                (Some((old_key, old_value)), Some((new_key, new_value))) if old_key == new_key => {
                    if old_value != new_value {
                        tx.put(new_key.clone(), new_value.clone(), None)
                            .map_err(CassieError::from)?;
                        puts += 1;
                    }
                }
                _ => {
                    if let Some((old_key, _)) = old_entry {
                        tx.delete(old_key).map_err(CassieError::from)?;
                        deletes += 1;
                    }
                    if let Some((new_key, new_value)) = new_entry {
                        tx.put(new_key, new_value, None)
                            .map_err(CassieError::from)?;
                        puts += 1;
                    }
                }
            }
        }

        check_document_write_failure_point(DocumentWriteFailurePoint::ScalarIndex)?;

        Ok((deletes, puts))
    }

    /// # Errors
    ///
    /// Returns an error when the collection's scalar indexes cannot be read or rebuilt.
    pub fn rebuild_scalar_indexes_for_collection(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let collection = self.canonical_collection_name(collection);
        for index in self.list_indexes()?.into_iter().filter(|index| {
            index.collection == collection && Self::scalar_index_supports_storage(index)
        }) {
            self.rebuild_scalar_index_for_index(&index)?;
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when the current scalar index cannot be read or rebuilt.
    pub fn rebuild_scalar_index_for_index(&self, index: &IndexMeta) -> Result<(), CassieError> {
        self.rebuild_scalar_generation(index, false)
    }

    /// Rebuilds the installed index and upgrades a legacy JSONB generation.
    /// # Errors
    /// Returns a conflict, key conversion, resource, or storage error.
    pub fn reindex_scalar_index_for_index(&self, index: &IndexMeta) -> Result<(), CassieError> {
        self.rebuild_scalar_generation(index, true)
    }

    fn rebuild_scalar_generation(
        &self,
        index: &IndexMeta,
        upgrade_jsonb: bool,
    ) -> Result<(), CassieError> {
        let write_gate = self.collection_write_gate(&index.collection);
        let _write_guard = write_gate.lock();
        let Some(current_index) = self.get_index(&index.collection, &index.name)? else {
            return Ok(());
        };
        if upgrade_jsonb {
            let row_schema = self.row_schema(&current_index.collection)?;
            if self.legacy_jsonb_unique_index(&current_index, &row_schema)? {
                return self.rebuild_legacy_jsonb_index(&current_index, &row_schema);
            }
        }
        self.rebuild_scalar_index_for_index_locked(&current_index)
    }

    fn rebuild_scalar_index_for_index_locked(&self, index: &IndexMeta) -> Result<(), CassieError> {
        if !Self::scalar_index_supports_storage(index) {
            self.delete_scalar_index_data(&index.collection, &index.name)?;
            return Ok(());
        }

        let row_schema = self.row_schema(&index.collection)?;
        let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
        self.commit_index_build_batch(&index.collection, |tx| {
            Self::delete_keys_with_prefix(
                tx,
                Self::scalar_index_data_prefix(relation_id, index_id),
            )?;
            self.visit_rows_for_build(&index.collection, |rows| {
                for row in rows {
                    if let Some((key, value)) = Self::scalar_index_entry(
                        index,
                        &row.id,
                        &row.payload,
                        &row_schema,
                        &self.value_hooks(),
                    )? {
                        tx.put(key, value, None).map_err(CassieError::from)?;
                    }
                }
                Ok(())
            })
        })
    }

    pub(super) fn rebuild_prepared_scalar_index_for_index(
        &self,
        index: &IndexMeta,
        caller: super::index_publication::PublicationCaller,
    ) -> Result<(), CassieError> {
        if !Self::scalar_index_supports_storage(index) {
            return Ok(());
        }
        if self.get_index(&index.collection, &index.name)?.is_some() {
            return self.rebuild_scalar_index_for_index(index);
        }

        let row_schema = self.row_schema(&index.collection)?;
        let diagnostic = (caller == super::index_publication::PublicationCaller::Statement)
            .then_some(self.value_hooks().duplicate_index_diagnostic)
            .flatten();
        if index.unique {
            self.delete_data_keys_with_prefix_in_batches(
                &index.collection,
                &key_encoding::unique_index_reservation_prefix_for(
                    &index.collection,
                    index
                        .reservation_identity_details()
                        .map_err(CassieError::Parse)?,
                ),
            )?;
        }
        let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
        let prefix = Self::scalar_index_data_prefix(relation_id, index_id);
        self.delete_prepared_scalar_index_data_in_batches(&index.collection, &prefix)?;
        let mut batches = 0_usize;
        self.visit_rows_for_build(&index.collection, |rows| {
            self.write_prepared_scalar_index_batch(index, rows, &row_schema, diagnostic)?;
            batches += 1;
            if batches.is_multiple_of(SCALAR_INDEX_FLUSH_INTERVAL_BATCHES) {
                self.flush_index_build(&index.collection)?;
            }
            Ok(())
        })?;
        if batches.is_multiple_of(SCALAR_INDEX_FLUSH_INTERVAL_BATCHES) {
            return Ok(());
        }
        self.flush_index_build(&index.collection)
    }

    /// Writes the entries and unique keys of `rows`, a batch per transaction.
    fn write_prepared_scalar_index_rows(
        &self,
        index: &IndexMeta,
        rows: &[super::DocumentRef],
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        let batch_count = rows.len().div_ceil(SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE);
        for (batch_index, range) in scalar_index_build_ranges(rows.len()).enumerate() {
            self.write_prepared_scalar_index_batch(index, &rows[range], row_schema, None)?;
            if should_flush_scalar_index_batch(batch_index + 1, batch_count) {
                self.flush_index_build(&index.collection)?;
            }
        }
        Ok(())
    }

    /// Writes the entries and unique keys of `rows` in one transaction. Fails
    /// when a unique key of theirs already belongs to another row.
    fn write_prepared_scalar_index_batch(
        &self,
        index: &IndexMeta,
        rows: &[super::DocumentRef],
        row_schema: &RowSchema,
        diagnostic: Option<super::core::DuplicateIndexDiagnostic>,
    ) -> Result<(), CassieError> {
        let hooks = self.value_hooks();
        self.commit_index_build_batch(&index.collection, |tx| {
            for row in rows {
                let owner =
                    Self::write_prepared_scalar_index_row(tx, index, row, row_schema, &hooks)?;
                if let Some(owner) = owner {
                    return Err(self.duplicate_key_of(index, row_schema, &owner, diagnostic));
                }
            }
            Ok(())
        })
    }

    /// The error for a row whose unique key the row `owner` has. The message
    /// gives the values of `owner`: a key can lose the original spelling, such
    /// as the scale of a number.
    fn duplicate_key_of(
        &self,
        index: &IndexMeta,
        schema: &RowSchema,
        owner: &str,
        diagnostic: Option<super::core::DuplicateIndexDiagnostic>,
    ) -> CassieError {
        let Some(diagnostic) = diagnostic else {
            return unique_index_violation(index, &index.collection);
        };
        match self.get_document(&index.collection, owner) {
            Ok(Some(first)) => {
                let payload = &first.payload;
                diagnostic(index, StoredRow { payload, schema })
            }
            Ok(None) => unique_index_violation(index, &index.collection),
            Err(error) => error,
        }
    }

    /// Writes the entry and the unique key of `row`. Returns the row that has
    /// this key already, if there is one.
    fn write_prepared_scalar_index_row(
        tx: &mut super::AdapterTransaction,
        index: &IndexMeta,
        row: &super::DocumentRef,
        row_schema: &RowSchema,
        hooks: &StorageValueHooks,
    ) -> Result<Option<String>, CassieError> {
        let canonical = scalar_index_canonical_payload(row_schema, &row.payload);
        if index.unique
            && Self::payload_matches_scalar_index_predicate(
                index,
                &canonical,
                row_schema,
                hooks.evaluate_scalar_predicate,
            )?
        {
            let evaluator = scalar_expression_evaluator(&index.name, hooks);
            if let Some(values) =
                Self::scalar_index_key_values(index, &canonical, row_schema, &evaluator)?
            {
                let reservation = key_encoding::unique_index_reservation_key_for(
                    &index.collection,
                    index
                        .reservation_identity_details()
                        .map_err(CassieError::Parse)?,
                    &values,
                )?;
                let owner = tx.get(&reservation).map_err(CassieError::from)?;
                if let Some(owner) = owner.filter(|owner| owner.as_ref() != row.id.as_bytes()) {
                    return Ok(Some(String::from_utf8_lossy(&owner).into_owned()));
                }
                tx.put(reservation, row.id.as_bytes().to_vec(), None)
                    .map_err(CassieError::from)?;
            }
        }
        if let Some((key, value)) =
            Self::scalar_index_entry(index, &row.id, &canonical, row_schema, hooks)?
        {
            tx.put(key, value, None).map_err(CassieError::from)?;
        }
        Ok(None)
    }

    fn validate_unique_index_rows(
        &self,
        index: &IndexMeta,
        rows: &[crate::adapter::DocumentRef],
    ) -> Result<(), CassieError> {
        self.validate_unique_index_rows_with(index, rows, None)
    }

    fn validate_unique_index_rows_with(
        &self,
        index: &IndexMeta,
        rows: &[super::DocumentRef],
        diagnostic: Option<super::core::DuplicateIndexDiagnostic>,
    ) -> Result<(), CassieError> {
        let mut owners = HashMap::<Vec<u8>, &super::DocumentRef>::new();
        let row_schema = self.row_schema(&index.collection)?;
        for row in rows {
            let canonical = scalar_index_canonical_payload(&row_schema, &row.payload);
            if !Self::payload_matches_scalar_index_predicate(
                index,
                &canonical,
                &row_schema,
                self.value_hooks().evaluate_scalar_predicate,
            )? {
                continue;
            }
            let evaluator = scalar_expression_evaluator(&index.name, &self.value_hooks());
            let Some(values) =
                Self::scalar_index_key_values(index, &canonical, &row_schema, &evaluator)?
            else {
                continue;
            };
            let key = key_encoding::unique_index_reservation_key_for(
                &index.collection,
                index
                    .reservation_identity_details()
                    .map_err(CassieError::Parse)?,
                &values,
            )?;
            if let Some(first) = owners.insert(key, row) {
                // Key carriers can lose the original spelling (e.g. numeric
                // display scale). Report the first row's values instead.
                if let Some(diagnostic) = diagnostic {
                    return Err(diagnostic(
                        index,
                        StoredRow {
                            payload: &first.payload,
                            schema: &row_schema,
                        },
                    ));
                }
                return Err(unique_index_violation(index, &index.collection));
            }
        }
        Ok(())
    }

    pub(in crate::adapter) fn delete_data_keys_with_prefix_in_batches(
        &self,
        collection: &str,
        prefix: &[u8],
    ) -> Result<(), CassieError> {
        let mut batches_since_flush = 0;
        loop {
            let keys = self
                .raw_scan_prefix_page_for_collection(
                    collection,
                    prefix,
                    SCALAR_INDEX_BUILD_WRITE_BATCH_SIZE,
                )?
                .into_iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>();
            if keys.is_empty() {
                if batches_since_flush > 0 {
                    self.flush_index_build(collection)?;
                }
                return Ok(());
            }
            self.commit_index_build_batch(collection, |tx| {
                keys.iter()
                    .try_for_each(|key| tx.delete(key.clone()).map_err(CassieError::from))
            })?;
            batches_since_flush += 1;
            if batches_since_flush == SCALAR_INDEX_FLUSH_INTERVAL_BATCHES {
                self.flush_index_build(collection)?;
                batches_since_flush = 0;
            }
        }
    }

    fn delete_prepared_scalar_index_data_in_batches(
        &self,
        collection: &str,
        prefix: &[u8],
    ) -> Result<(), CassieError> {
        self.delete_data_keys_with_prefix_in_batches(collection, prefix)
    }

    /// Removes what a failed build of `index` stored. An index that was already
    /// published keeps its entries: a failed rebuild of it stores nothing.
    pub(super) fn delete_unpublished_scalar_index_data(
        &self,
        index: &IndexMeta,
    ) -> Result<(), CassieError> {
        if !Self::scalar_index_supports_storage(index)
            || self.get_index(&index.collection, &index.name)?.is_some()
        {
            return Ok(());
        }
        if index.unique {
            let identity = index
                .reservation_identity_details()
                .map_err(CassieError::Parse)?;
            let reservations =
                key_encoding::unique_index_reservation_prefix_for(&index.collection, identity);
            self.delete_data_keys_with_prefix_in_batches(&index.collection, &reservations)?;
        }
        let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
        let prefix = Self::scalar_index_data_prefix(relation_id, index_id);
        self.delete_prepared_scalar_index_data_in_batches(&index.collection, &prefix)
    }

    /// # Errors
    ///
    /// Returns an error if the index cannot be inspected or its data removed.
    pub fn delete_scalar_index_data(
        &self,
        collection: &str,
        index_name: &str,
    ) -> Result<(), CassieError> {
        let Some(index) = self.get_index(collection, index_name)? else {
            return Ok(());
        };
        let (relation_id, index_id) = Self::scalar_index_storage_ids(&index)?;
        let prefix = Self::scalar_index_data_prefix(relation_id, index_id);
        self.delete_prepared_scalar_index_data_in_batches(&index.collection, &prefix)?;
        Ok(())
    }

    /// Whether storage keeps entries and unique keys for `index`. It keeps none
    /// for an outdated one, whose keys cannot be trusted.
    fn scalar_index_supports_storage(index: &IndexMeta) -> bool {
        index.kind == IndexKind::Scalar
            && !index.is_outdated()
            && (!index.normalized_fields().is_empty() || !index.normalized_expressions().is_empty())
    }

    fn scalar_index_storage_ids(index: &IndexMeta) -> Result<(u64, u64), CassieError> {
        let relation_id = index.relation_id().ok_or_else(|| {
            CassieError::Parse(format!("index '{}' is missing its relation id", index.name))
        })?;
        let index_id = index.storage_id().ok_or_else(|| {
            CassieError::Parse(format!("index '{}' is missing its storage id", index.name))
        })?;
        Ok((relation_id, index_id))
    }

    fn scalar_index_entry(
        index: &IndexMeta,
        id: &str,
        payload: &serde_json::Value,
        row_schema: &RowSchema,
        hooks: &StorageValueHooks,
    ) -> Result<Option<ScalarIndexEntry>, CassieError> {
        if !Self::scalar_index_supports_storage(index)
            || !Self::payload_matches_scalar_index_predicate(
                index,
                payload,
                row_schema,
                hooks.evaluate_scalar_predicate,
            )?
        {
            return Ok(None);
        }

        let evaluator = scalar_expression_evaluator(&index.name, hooks);
        let Some(key_values) =
            Self::scalar_index_key_values(index, payload, row_schema, &evaluator)?
        else {
            return Ok(None);
        };
        let (relation_id, index_id) = Self::scalar_index_storage_ids(index)?;
        let key = key_encoding::scalar_index_entry_key(relation_id, index_id, &key_values, id)?;
        let stored_fields = Self::scalar_index_stored_fields(index, payload);
        let value = if stored_fields.is_empty() {
            Vec::new()
        } else {
            encode_covering_fields(&stored_fields)
        };
        Ok(Some((key, value)))
    }

    /// # Errors
    ///
    /// Returns a typed expression-evaluation or persisted key-conversion error.
    pub fn scalar_index_key_values<E: From<CassieError>>(
        index: &IndexMeta,
        payload: &serde_json::Value,
        row_schema: &RowSchema,
        evaluator: &impl ScalarExpressionEvaluator<Error = E>,
    ) -> Result<Option<Vec<serde_json::Value>>, ScalarExpressionEvaluationError<E>> {
        let mut values = Vec::new();
        for field in index.normalized_fields() {
            let exact_jsonb = index.jsonb_key_version() == Some("1")
                && jsonb_keys::is_jsonb_field(row_schema, &field);
            let is_json = row_schema.active_field(&field).is_some_and(|field_meta| {
                matches!(
                    field_meta.data_type.flattened(),
                    DataType::Json | DataType::Jsonb
                )
            });
            let Some(value) = payload.get(&field) else {
                // A row without the field holds SQL NULL in it. Only an exact
                // JSONB key tells that apart from a stored JSON null.
                if index.nulls_not_distinct() && (exact_jsonb || !is_json) {
                    values.push(serde_json::Value::Null);
                    continue;
                }
                return Ok(None);
            };
            if value.is_null() && !index.nulls_not_distinct() && !is_json {
                return Ok(None);
            }
            values.push(if exact_jsonb {
                jsonb_keys::jsonb_component(value)
                    .map_err(|error| ScalarExpressionEvaluationError::Evaluation(E::from(error)))?
            } else {
                index_key_field_value(row_schema, &field, value)
            });
        }

        let expressions = index.normalized_expressions();
        if expressions.is_empty() {
            return Ok(Some(values));
        }

        let row = StoredRow {
            payload,
            schema: row_schema,
        };
        let expression_values = crate::scalar_index::evaluate_expression_index_values_with(
            &expressions,
            row,
            index.nulls_not_distinct(),
            evaluator,
            |expression, value| {
                if index.jsonb_key_version() == Some("1")
                    && !matches!(value, Value::Null)
                    && evaluator
                        .is_jsonb(expression, row_schema)
                        .map_err(ScalarExpressionEvaluationError::Evaluation)?
                {
                    jsonb_keys::jsonb_expression_component(value).map_err(|error| {
                        ScalarExpressionEvaluationError::Evaluation(E::from(error))
                    })
                } else {
                    crate::scalar_index::expression_key(value)
                        .map_err(ScalarExpressionEvaluationError::UnsupportedValue)
                }
            },
        )?;
        let Some(expression_values) = expression_values else {
            return Ok(None);
        };
        values.extend(expression_values);

        Ok(Some(values))
    }

    fn scalar_index_stored_fields(
        index: &IndexMeta,
        payload: &serde_json::Value,
    ) -> BTreeMap<String, serde_json::Value> {
        let mut fields = BTreeMap::new();
        for field in index
            .normalized_fields()
            .into_iter()
            .chain(index.normalized_include_fields())
        {
            if let Some(value) = payload.get(&field) {
                fields.entry(field).or_insert_with(|| value.clone());
            }
        }
        fields
    }

    /// # Errors
    ///
    /// Returns a definition error or the original error from the predicate evaluator.
    pub fn payload_matches_scalar_index_predicate<E>(
        index: &IndexMeta,
        payload: &serde_json::Value,
        row_schema: &RowSchema,
        evaluate: impl FnOnce(&str, &str, StoredRow<'_>) -> Result<bool, E>,
    ) -> Result<bool, E>
    where
        E: From<crate::StorageError>,
    {
        cassie_sql::definition_guard::index(
            index.definition_semantics_version,
            &index.expressions,
            index.predicate.as_deref(),
        )
        .map_err(|error| E::from(crate::StorageError::from(error)))?;
        let Some(raw_predicate) = index.predicate.as_ref() else {
            return Ok(true);
        };
        let row = StoredRow {
            payload,
            schema: row_schema,
        };
        evaluate(&index.name, raw_predicate, row)
    }
}

/// Returns the payload with each field in the form its row blob decodes to.
///
/// Row blobs decode `FLOAT` columns as floats and `DATE`/`TIME`/`TIMESTAMP`
/// and other typed
/// text columns in their canonical form, so index backfill, delete-side
/// maintenance, and index probes all encode those keys canonically. Incoming
/// write payloads can still carry integer-shaped numbers for `FLOAT` columns
/// or non-canonical temporal text (offsets, short fractions, a space
/// separator); canonicalizing them keeps incrementally maintained keys
/// identical to the stored values.
#[doc(hidden)]
#[must_use]
pub fn scalar_index_canonical_payload<'a>(
    row_schema: &RowSchema,
    payload: &'a serde_json::Value,
) -> Cow<'a, serde_json::Value> {
    let Some(object) = payload.as_object() else {
        return Cow::Borrowed(payload);
    };
    let canonical_fields = row_schema
        .active_fields_by_id()
        .into_iter()
        .filter_map(|field| {
            let value = object.get(&field.name)?;
            let canonical = canonical_field_value(&field.data_type, value)?;
            (&canonical != value).then(|| (field.name.clone(), canonical))
        })
        .collect::<Vec<_>>();
    if canonical_fields.is_empty() {
        return Cow::Borrowed(payload);
    }

    let mut canonical = object.clone();
    for (field, value) in canonical_fields {
        canonical.insert(field, value);
    }
    Cow::Owned(serde_json::Value::Object(canonical))
}

/// The key form of a stored field value. `numeric`, `real`, date, timestamp
/// and `interval` carriers become order-preserving, value-canonical key text (equal values key
/// equally and the byte order is the value order); every other value is used as
/// stored. A domain column keys as its base type.
#[doc(hidden)]
#[must_use]
pub fn index_key_field_value(
    row_schema: &RowSchema,
    field: &str,
    value: &serde_json::Value,
) -> serde_json::Value {
    use types::extended::{index_key, ExtendedType};
    let Some(field_meta) = row_schema.active_field(field) else {
        return value.clone();
    };
    match field_meta.data_type.flattened() {
        DataType::Extended(ExtendedType::Numeric(_)) => index_key::numeric_index_carrier(value),
        DataType::Extended(ExtendedType::Real) => index_key::real_stored_index_carrier(value),
        DataType::Extended(ExtendedType::Interval { .. }) => {
            index_key::interval_index_carrier(value)
        }
        DataType::Float => index_key::float_index_carrier(value),
        data_type if index_key::is_keyed_by_date(data_type) => index_key::date_index_carrier(value),
        _ => None,
    }
    .unwrap_or_else(|| value.clone())
}

#[doc(hidden)]
#[must_use]
pub fn canonical_field_value(
    data_type: &DataType,
    value: &serde_json::Value,
) -> Option<serde_json::Value> {
    let canonical_text = match data_type.flattened() {
        DataType::Uuid => {
            return value
                .as_str()
                .and_then(|value| uuid::Uuid::parse_str(value).ok())
                .map(|value| serde_json::Value::String(value.to_string()));
        }
        DataType::Bytea => {
            return value
                .as_str()
                .and_then(|value| crate::row_blob::canonical_bytea_text(value).ok())
                .map(serde_json::Value::String);
        }
        DataType::Float => {
            return value
                .as_number()
                .filter(|number| !number.is_f64())
                .and_then(serde_json::Number::as_f64)
                .and_then(serde_json::Number::from_f64)
                .map(serde_json::Value::Number);
        }
        DataType::Char { .. } => {
            return value
                .as_str()
                .map(types::char_text::canonical_char_text)
                .map(|text| serde_json::Value::String(text.to_string()));
        }
        DataType::Array(element)
            if matches!(
                element.flattened(),
                DataType::Extended(
                    types::extended::ExtendedType::TimestampTz { .. }
                        | types::extended::ExtendedType::TimeTz { .. }
                )
            ) =>
        {
            // Older rows held a string in place of the typed instant. Compare
            // their keys in the same representation, preserving array bounds.
            let array = types::SqlArray::from_storage_json_typed(value, element).ok()?;
            return Some(array.to_storage_json());
        }
        data_type @ DataType::Extended(_) => {
            return types::stored_text::stored_text(value.as_str()?, data_type)
                .map(serde_json::Value::String);
        }
        DataType::Date => types::temporal::canonical_date,
        DataType::Time => types::temporal::canonical_time,
        DataType::Timestamp => types::temporal::canonical_timestamp,
        _ => return None,
    };
    canonical_text(value.as_str()?)
        .ok()
        .map(serde_json::Value::String)
}

#[cfg(test)]
mod tests;
