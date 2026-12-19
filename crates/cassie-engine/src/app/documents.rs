#[path = "null_safe_checks.rs"]
mod null_safe_checks;
use super::vector_helpers::project_payload_fields;
use super::{
    BTreeMap, Cassie, CassieSession, ConstraintCheck, ConstraintOperator, DocumentRef,
    FieldConstraint, Instant, MidgeScanTimings, RowDecode, RowFilter, TransactionRowChange, Uuid,
};
use cassie_runtime::CassieError;

mod canonical_values;
#[cfg(test)]
pub(crate) mod commit_window_pause;
mod controlled;
mod payload_keys;

#[cfg(test)]
mod validation_tests;

impl Cassie {
    pub(crate) fn write_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: Option<String>,
        payload: serde_json::Value,
        apply_defaults: bool,
        exclude_id: Option<&str>,
    ) -> Result<String, CassieError> {
        self.write_document_for_session_with_cancellation(
            session,
            collection,
            controlled::DocumentWriteRequest::new(id, payload, apply_defaults, exclude_id),
        )
    }

    fn write_document_for_session_with_cancellation(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        request: controlled::DocumentWriteRequest<'_>,
    ) -> Result<String, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            request.cancellation,
        );
        if let Some(session) = session {
            session.ensure_transaction_writable()?;
        }
        let collections = self.referential_write_collections(collection);
        self.midge.with_collection_write_gates(&collections, || {
            self.write_document_for_session_with_held_collection_gates(session, collection, request)
        })
    }

    fn write_document_for_session_with_held_collection_gates(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        request: controlled::DocumentWriteRequest<'_>,
    ) -> Result<String, CassieError> {
        let controlled::DocumentWriteRequest {
            id,
            payload,
            apply_defaults,
            exclude_id,
            cancellation,
        } = request;
        let payload = self.prepare_document_write_for_session(
            session,
            collection,
            payload,
            apply_defaults,
            exclude_id,
        )?;
        controlled::check_document_cancellation(cancellation)?;

        if let Some(session) = session {
            if session.is_transaction_active() {
                // Time-ordered identities keep scans in insertion order.
                let id = id.unwrap_or_else(|| Uuid::now_v7().to_string());
                session.stage_document_write(collection, id.clone(), payload)?;
                return Ok(id);
            }
        }

        let options = self.document_write_options(collection);
        let (row_id, stats, row_delta) = self
            .midge
            .put_document_with_stats_and_options(collection, id, payload, &options)?;
        self.runtime
            .record_projection_write_batch(collection.to_string(), &stats);
        self.refresh_runtime_data_epoch()?;
        #[cfg(test)]
        commit_window_pause::reach();
        self.refresh_document_write_metadata(collection, row_delta, &stats)?;
        Ok(row_id)
    }

    /// Validate defaulted candidates without consulting uncommitted unique owners.
    pub(crate) fn prepare_upsert_candidate(
        &self,
        collection: &str,
        mut payload: serde_json::Value,
    ) -> Result<serde_json::Value, CassieError> {
        let schema = self
            .catalog
            .get_schema(collection)
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_string()))?;
        payload_keys::normalize_payload_keys(collection, &schema.fields, &mut payload)?;
        let constraints = self.catalog.get_constraints(collection);
        canonical_values::canonicalize_typed_values(&schema.fields, &mut payload);
        Self::validate_payload_schema(collection, &schema, &payload)?;
        self.validate_domain_columns(None, collection, &schema, &payload, None)?;
        self.validate_row_constraints(collection, &payload, &constraints)?;
        Ok(payload)
    }

    pub(crate) fn prepare_document_write_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: serde_json::Value,
        apply_defaults: bool,
        exclude_id: Option<&str>,
    ) -> Result<serde_json::Value, CassieError> {
        let (payload, constraints) = self.prepare_document_write_deferring_foreign_keys(
            session,
            collection,
            payload,
            apply_defaults,
            exclude_id,
        )?;
        self.validate_foreign_keys_for_session(session, collection, &payload, &constraints)?;
        Ok(payload)
    }

    /// Prepares a document write without checking FOREIGN KEY references.
    ///
    /// Returns the collection constraints so the caller can check references,
    /// for example once per distinct parent key across a batch of rows.
    pub(crate) fn prepare_document_write_deferring_foreign_keys(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        mut payload: serde_json::Value,
        apply_defaults: bool,
        exclude_id: Option<&str>,
    ) -> Result<(serde_json::Value, Vec<FieldConstraint>), CassieError> {
        let schema = self
            .catalog
            .get_schema(collection)
            .ok_or_else(|| CassieError::CollectionNotFound(collection.to_string()))?;
        payload_keys::normalize_payload_keys(collection, &schema.fields, &mut payload)?;

        let constraints = self.catalog.get_constraints(collection);
        if apply_defaults && !constraints.is_empty() {
            super::defaults::apply_default_values(self, session, &mut payload, &constraints)?;
        }
        if apply_defaults {
            self.apply_domain_defaults(collection, &mut payload)?;
        }
        canonical_values::canonicalize_typed_values(&schema.fields, &mut payload);

        Self::validate_payload_schema(collection, &schema, &payload)?;
        self.validate_domain_columns(session, collection, &schema, &payload, exclude_id)?;

        let indexes = self.catalog.list_vector_indexes(collection);
        if !indexes.is_empty() {
            self.apply_vector_indexes(collection, &mut payload, indexes.as_slice())?;
        }

        self.validate_constraints_for_session(
            session,
            collection,
            &payload,
            &constraints,
            exclude_id,
        )?;
        self.validate_unique_indexes_for_session(session, collection, &payload, exclude_id, None)?;

        Ok((payload, constraints))
    }

    pub(crate) fn put_prepared_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: String,
        payload: serde_json::Value,
    ) -> Result<String, CassieError> {
        if let Some(session) = session {
            session.ensure_transaction_writable()?;
            if session.is_transaction_active() {
                session.stage_document_write(collection, id.clone(), payload)?;
                return Ok(id);
            }
        }

        let options = self.document_write_options(collection);
        let (row_id, stats, row_delta) = self.midge.put_document_with_stats_and_options(
            collection,
            Some(id),
            payload,
            &options,
        )?;
        self.runtime
            .record_projection_write_batch(collection.to_string(), &stats);
        self.refresh_runtime_data_epoch()?;
        self.refresh_document_write_metadata(collection, row_delta, &stats)?;
        Ok(row_id)
    }

    pub(crate) fn delete_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
    ) -> Result<bool, CassieError> {
        self.delete_document_for_session_with_cancellation(session, collection, id, None)
    }

    fn delete_document_for_session_with_cancellation(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
        cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    ) -> Result<bool, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            cancellation,
        );
        let collections = self.referential_write_collections(collection);
        self.midge.with_collection_write_gates(&collections, || {
            self.delete_document_for_session_with_held_collection_gates(
                session,
                collection,
                id,
                cancellation,
            )
        })
    }

    #[doc(hidden)]
    pub fn delete_document_with_referential_actions(
        &self,
        collection: &str,
        id: &str,
        cancellation: &cassie_runtime::controls::QueryCancellationHandle,
    ) -> Result<bool, CassieError> {
        self.check_storage_recovery_required()?;
        let _publication_controls = crate::midge::adapter::PublicationControlScope::for_request(
            &self.runtime.limits(),
            Some(cancellation),
        );
        let collections = self.referential_write_collections(collection);
        self.midge.with_collection_write_gates(&collections, || {
            controlled::check_document_cancellation(Some(cancellation))?;
            let Some(document) = self.get_document_for_session(None, collection, id)? else {
                return Ok(false);
            };
            crate::executor::delete_document_with_referential_actions(
                self,
                collection,
                id,
                &document.payload,
                cancellation.clone(),
            )
        })
    }

    fn delete_document_for_session_with_held_collection_gates(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
        cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    ) -> Result<bool, CassieError> {
        controlled::check_document_cancellation(cancellation)?;
        if let Some(session) = session {
            session.ensure_transaction_writable()?;
            if session.is_transaction_active() {
                let existed = self
                    .get_document_for_session(Some(session), collection, id)?
                    .is_some();
                session.stage_document_delete(collection, id.to_string())?;
                return Ok(existed);
            }
        }

        let options = self.document_write_options(collection);
        let (removed, stats, row_delta) = self
            .midge
            .delete_document_with_stats_and_options(collection, id, &options)?;
        self.runtime
            .record_projection_write_batch(collection.to_string(), &stats);
        self.refresh_runtime_data_epoch()?;
        self.refresh_document_write_metadata(collection, row_delta, &stats)?;
        Ok(removed)
    }

    fn refresh_runtime_data_epoch(&self) -> Result<(), CassieError> {
        self.runtime.set_data_epoch(self.midge.data_epoch()?);
        Ok(())
    }

    pub(crate) fn get_document_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        id: &str,
    ) -> Result<Option<DocumentRef>, CassieError> {
        if let Some(session) = session {
            if let Some(change) = session.read_document_change(collection, id) {
                return Ok(match change {
                    TransactionRowChange::Upsert(payload) => Some(DocumentRef {
                        id: id.to_string(),
                        payload,
                    }),
                    TransactionRowChange::Delete => None,
                });
            }
        }

        Ok(self.midge.get_document(collection, id)?)
    }

    pub(crate) fn scan_projected_documents_batched_for_session_with_filter_and_timings(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        batch_size: usize,
        fields: &[String],
        filter: Option<&RowFilter>,
        limit: Option<usize>,
    ) -> Result<(Vec<Vec<DocumentRef>>, MidgeScanTimings), CassieError> {
        let started = Instant::now();
        let mut timings = MidgeScanTimings::default();
        let collection_changes = session.map(|session| session.staged_write_snapshot(collection));
        if collection_changes
            .as_ref()
            .is_none_or(super::session::StagedWriteSnapshot::is_empty)
        {
            let (batches, scan_timings) = self
                .midge
                .scan_projected_rows_batched_filter_limit_with_timings(
                    collection,
                    batch_size,
                    fields.to_vec(),
                    filter,
                    limit,
                )?;
            let measured = scan_timings.scan.saturating_add(scan_timings.row_decode);
            timings = scan_timings;
            timings.scan = timings
                .scan
                .saturating_add(started.elapsed().saturating_sub(measured));
            return Ok((batches, timings));
        }

        let mut rows = self
            .midge
            .scan_rows_for_rebuild(collection, RowDecode::ProjectedHistorical(fields.to_vec()))?
            .into_iter()
            .map(|document| (document.id.clone(), document))
            .collect::<BTreeMap<_, _>>();

        let collection_changes = collection_changes.expect("nonempty staged snapshot selected");
        for (id, change) in collection_changes.ordered_changes() {
            match change {
                TransactionRowChange::Upsert(payload) => {
                    rows.insert(
                        id.clone(),
                        DocumentRef {
                            id: id.clone(),
                            payload: project_payload_fields(payload, fields),
                        },
                    );
                }
                TransactionRowChange::Delete => {
                    rows.remove(id);
                }
            }
        }

        let batch_size = batch_size.max(1);
        let mut batches = Vec::new();
        let mut current = Vec::with_capacity(batch_size);
        for document in rows.into_values() {
            current.push(document);
            if current.len() >= batch_size {
                batches.push(current);
                current = Vec::with_capacity(batch_size);
            }
        }
        if !current.is_empty() {
            batches.push(current);
        }

        let measured = timings.scan.saturating_add(timings.row_decode);
        timings.scan = timings
            .scan
            .saturating_add(started.elapsed().saturating_sub(measured));

        Ok((batches, timings))
    }

    fn validate_payload_schema(
        collection: &str,
        schema: &cassie_catalog::CollectionSchema,
        payload: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let object = payload
            .as_object()
            .ok_or_else(|| Self::type_input_error("document", payload))?;

        for (field, value) in object {
            let expected = schema
                .fields
                .iter()
                .find(|entry| entry.name == *field)
                .ok_or_else(|| {
                    cassie_runtime::DiagnosticError::new(
                        "42703",
                        format!("field '{field}' is not defined on collection '{collection}'"),
                    )
                })?
                .data_type
                .clone();
            Self::validate_value_against_data_type(field, &expected, value)?;
        }

        Ok(())
    }

    fn validate_value_against_data_type(
        field: &str,
        expected: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        if value.is_null() {
            return Ok(());
        }

        match expected {
            crate::types::DataType::Null => Self::invalid_type_input("null", value),
            crate::types::DataType::SmallInt => super::integer_range::validate_in_range(
                field,
                value,
                "smallint",
                "smallint",
                |number| i16::try_from(number).is_ok(),
            ),
            crate::types::DataType::Int => super::integer_range::validate_in_range(
                field,
                value,
                "integer",
                "integer",
                |number| i32::try_from(number).is_ok(),
            ),
            crate::types::DataType::BigInt => super::integer_range::validate_bigint(field, value),
            crate::types::DataType::Extended(kind) => kind
                .from_json(value)
                .map(|_| ())
                .map_err(CassieError::TypeInput),
            crate::types::DataType::ObjectId(kind) => super::integer_range::validate_in_range(
                field,
                value,
                kind.name(),
                kind.name(),
                |number| (0..=crate::types::object_id::MAX_OID).contains(&number),
            ),
            crate::types::DataType::Float => Self::validate_float(field, value),
            crate::types::DataType::Boolean => Self::validate_boolean(field, value),
            crate::types::DataType::Name => {
                if value
                    .as_str()
                    .is_some_and(|text| text.len() <= crate::types::name::MAX_NAME_BYTES)
                {
                    Ok(())
                } else if value.is_string() {
                    Err(cassie_runtime::DiagnosticError::new(
                        "22001",
                        "value too long for type name",
                    )
                    .into())
                } else {
                    Self::invalid_type_input("name", value)
                }
            }
            crate::types::DataType::Text | crate::types::DataType::Uuid => {
                Self::validate_text_or_uuid(field, expected, value)
            }
            crate::types::DataType::Char { length } => Self::validate_char(field, *length, value),
            crate::types::DataType::Varchar { length } => {
                Self::validate_varchar(field, *length, value)
            }
            crate::types::DataType::Bytea => Self::validate_bytea(field, value),
            crate::types::DataType::Date
            | crate::types::DataType::Time
            | crate::types::DataType::Timestamp => {
                Self::validate_string_only(field, expected, value)
            }
            crate::types::DataType::Jsonb => crate::types::jsonb::format(value)
                .map(|_| ())
                .map_err(CassieError::TypeInput),
            crate::types::DataType::JsonPath => Err(CassieError::Unsupported(
                "JSONPATH values cannot be stored in table columns".to_string(),
            )),
            crate::types::DataType::Json => Self::validate_json(field, value),
            crate::types::DataType::Vector(dimensions) => {
                Self::validate_vector(field, *dimensions, value)
            }
            crate::types::DataType::Array(inner) => Self::validate_array(field, inner, value),
            crate::types::DataType::Composite(descriptor) => {
                Self::validate_record(field, descriptor, value)
            }
            crate::types::DataType::Domain(descriptor) => {
                Self::validate_value_against_data_type(field, &descriptor.base, value)
            }
            crate::types::DataType::Enum(e) if e.has_storage_member(value) => Ok(()),
            crate::types::DataType::Enum(_) => Self::invalid_type_input("enum", value),
        }
    }

    fn invalid_vector<T>(field: &str, expected: T) -> Result<(), CassieError>
    where
        T: std::fmt::Display,
    {
        Err(CassieError::InvalidVector(format!(
            "field '{field}' expects {expected}"
        )))
    }

    fn invalid_type_input<T>(type_name: &str, value: T) -> Result<(), CassieError>
    where
        T: std::fmt::Display,
    {
        Err(Self::type_input_error(type_name, value))
    }

    fn type_input_error<T>(type_name: &str, value: T) -> CassieError
    where
        T: std::fmt::Display,
    {
        cassie_runtime::DiagnosticError::new(
            "22P02",
            format!("invalid input syntax for type {type_name}: {value}"),
        )
        .into()
    }

    fn validate_float(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if value.is_number() {
            Ok(())
        } else {
            Self::invalid_type_input("double precision", value)
        }
    }

    fn validate_boolean(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if value.is_boolean() {
            Ok(())
        } else {
            Self::invalid_type_input("boolean", value)
        }
    }

    fn validate_text_or_uuid(
        _field: &str,
        expected: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        if !value.is_string() {
            return Self::invalid_type_input(&expected.type_name(), value);
        }

        if let crate::types::DataType::Uuid = expected {
            let value = value.as_str().unwrap_or_default();
            if Uuid::parse_str(value).is_err() {
                return Self::invalid_type_input("uuid", serde_json::json!(value));
            }
        }

        Ok(())
    }

    fn validate_char(
        _field: &str,
        length: Option<u32>,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let value = value
            .as_str()
            .ok_or_else(|| Self::type_input_error("character", value))?;

        let max = length.unwrap_or(1) as usize;
        if value.chars().count() <= max {
            Ok(())
        } else {
            Err(cassie_runtime::DiagnosticError::new(
                "22001",
                format!("value too long for type character({max})"),
            )
            .into())
        }
    }

    fn validate_varchar(
        _field: &str,
        length: Option<u32>,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let value = value
            .as_str()
            .ok_or_else(|| Self::type_input_error("character varying", value))?;

        if let Some(length) = length {
            if value.chars().count() <= (length as usize) {
                Ok(())
            } else {
                Err(cassie_runtime::DiagnosticError::new(
                    "22001",
                    format!("value too long for type character varying({length})"),
                )
                .into())
            }
        } else {
            Ok(())
        }
    }

    fn validate_bytea(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if !value.is_string() {
            return Self::invalid_type_input("bytea", value);
        }

        Self::decode_bytea(value.as_str().unwrap_or_default())?;
        Ok(())
    }

    fn validate_string_only(
        _field: &str,
        expected: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let Some(text) = value.as_str() else {
            return Self::invalid_type_input(&expected.type_name(), value);
        };
        let valid = match expected {
            crate::types::DataType::Date => crate::types::temporal::canonical_date(text).is_ok(),
            crate::types::DataType::Time => crate::types::temporal::canonical_time(text).is_ok(),
            crate::types::DataType::Timestamp => {
                crate::types::temporal::canonical_timestamp(text).is_ok()
            }
            _ => true,
        };
        if valid {
            Ok(())
        } else {
            Self::invalid_type_input(&expected.type_name(), value)
        }
    }

    fn validate_json(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if value.is_object()
            || value.is_array()
            || value.is_string()
            || value.is_number()
            || value.is_boolean()
            || value.is_null()
        {
            Ok(())
        } else {
            Self::invalid_type_input("json", value)
        }
    }

    fn validate_vector(
        field: &str,
        dimensions: Option<usize>,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let expected =
            dimensions.map_or_else(|| "vector".to_string(), |size| format!("vector({size})"));
        let Some(array) = value.as_array() else {
            return Self::invalid_vector(field, expected);
        };
        if !(1..=16_000).contains(&array.len())
            || dimensions.is_some_and(|size| array.len() != size)
            || array.iter().any(|value| value.as_f64().is_none())
        {
            Self::invalid_vector(field, expected)
        } else {
            Ok(())
        }
    }

    fn validate_record(
        field: &str,
        descriptor: &crate::types::CompositeRef,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let stored = value
            .as_object()
            .and_then(|object| object.get(crate::types::composite::RECORD_STORAGE_KEY))
            .and_then(serde_json::Value::as_object)
            .and_then(|body| body.get("fields"))
            .and_then(serde_json::Value::as_array);
        let Some(stored) = stored else {
            return Self::invalid_type_input("record", value);
        };
        if stored.len() != descriptor.physical_len() {
            return Self::invalid_type_input("record", value);
        }
        for (declared, slot) in descriptor
            .fields
            .iter()
            .zip(descriptor.physical_positions())
        {
            let Some(value) = stored.get(slot) else {
                continue;
            };
            if !value.is_null() {
                Self::validate_value_against_data_type(
                    &format!("{field}.{}", declared.name),
                    &declared.data_type,
                    value,
                )?;
            }
        }
        Ok(())
    }

    fn validate_array(
        field: &str,
        inner: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        if value
            .as_object()
            .is_some_and(|object| object.contains_key("$cassie_array_v1"))
        {
            let array = crate::types::SqlArray::from_storage_json(value).map_err(|error| {
                cassie_runtime::DiagnosticError::new(
                    "22P02",
                    format!("field '{field}' has invalid SQL array: {error}"),
                )
            })?;
            let element_type = Self::array_element_type(inner);
            for element in array.elements_as_json() {
                Self::validate_value_against_data_type(field, element_type, &element)?;
            }
            return Ok(());
        }
        let Some(values) = value.as_array() else {
            return Self::invalid_type_input("array", value);
        };

        for value in values {
            Self::validate_value_against_data_type(field, inner, value)?;
        }

        Ok(())
    }

    fn array_element_type(mut data_type: &crate::types::DataType) -> &crate::types::DataType {
        while let crate::types::DataType::Array(inner) = data_type {
            data_type = inner;
        }
        data_type
    }

    fn decode_bytea(value: &str) -> Result<Vec<u8>, CassieError> {
        if !value.starts_with("\\x") {
            return Err(cassie_runtime::DiagnosticError::new(
                "22P02",
                "bytea expects hex format '\\x'",
            )
            .into());
        }

        if value.len() == 2 {
            return Ok(Vec::new());
        }

        if (value.len() - 2).rem_euclid(2) != 0 {
            return Err(cassie_runtime::DiagnosticError::new(
                "22P02",
                "bytea expects an even number of hex digits",
            )
            .into());
        }

        let raw = value.as_bytes();
        let mut out = Vec::with_capacity((value.len() - 2) / 2);
        let mut index = 2;
        while index < value.len() {
            let high = Self::decode_hex_digit(raw[index]).ok_or_else(|| {
                cassie_runtime::DiagnosticError::new("22P02", "invalid bytea hex digit")
            })?;
            let low = Self::decode_hex_digit(raw[index + 1]).ok_or_else(|| {
                cassie_runtime::DiagnosticError::new("22P02", "invalid bytea hex digit")
            })?;
            out.push(high << 4 | low);
            index += 2;
        }

        Ok(out)
    }

    fn decode_hex_digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    fn validate_constraints_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &serde_json::Value,
        constraints: &[FieldConstraint],
        exclude_id: Option<&str>,
    ) -> Result<(), CassieError> {
        self.validate_row_constraints(collection, payload, constraints)?;
        let object = payload
            .as_object()
            .ok_or_else(|| Self::type_input_error("document", payload))?;
        self.validate_uniques(session, collection, object, constraints, exclude_id)
    }

    fn validate_row_constraints(
        &self,
        collection: &str,
        payload: &serde_json::Value,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        let object = payload
            .as_object()
            .ok_or_else(|| Self::type_input_error("document", payload))?;
        let schema = self.catalog.get_schema(collection);

        crate::sql::definition_guard::constraints(constraints)?;
        for constraint in constraints {
            let existing = object.get(&constraint.field);

            if (constraint.not_null || constraint.primary_key)
                && super::field_value_is_sql_null(existing, schema.as_ref(), &constraint.field)
            {
                let constraint_name = if constraint.primary_key {
                    Some(crate::catalog::generated_constraint_name(
                        collection,
                        &constraint.field,
                        "PRIMARY KEY",
                    ))
                } else if constraint.not_null {
                    Some(crate::catalog::generated_constraint_name(
                        collection,
                        &constraint.field,
                        "NOT NULL",
                    ))
                } else {
                    None
                };
                return Err(CassieError::NotNullViolation {
                    table: collection.to_string(),
                    column: constraint.field.clone(),
                    constraint: constraint_name,
                });
            }

            if let Some(check) = &constraint.check {
                if !Self::satisfies_column_check(schema.as_ref(), existing, check)? {
                    return Err(CassieError::CheckViolation {
                        table: collection.to_string(),
                        column: check.field.clone(),
                        constraint: constraint.check_name.clone().unwrap_or_else(|| {
                            crate::catalog::generated_constraint_name(
                                collection,
                                &check.field,
                                "CHECK",
                            )
                        }),
                    });
                }
            }
        }

        Ok(())
    }

    pub(super) fn satisfies_check_constraint(
        value: &serde_json::Value,
        check: &ConstraintCheck,
        value_is_sql_null: bool,
    ) -> Result<bool, CassieError> {
        if matches!(
            check.operator,
            ConstraintOperator::IsDistinctFrom | ConstraintOperator::IsNotDistinctFrom
        ) {
            if let Some(expression) = check.bound_expression.as_deref() {
                return null_safe_checks::evaluate(value, check, expression, value_is_sql_null);
            }
            let equal = if check.value.is_null() {
                value_is_sql_null
            } else {
                !value_is_sql_null && super::check_numbers::values_equal(value, &check.value)
            };
            return Ok(if check.operator == ConstraintOperator::IsNotDistinctFrom {
                equal
            } else {
                !equal
            });
        }
        // A CHECK whose comparison evaluates to NULL is satisfied under SQL
        // three-valued logic, so a NULL operand never violates it.
        if value_is_sql_null || check.value.is_null() {
            return Ok(true);
        }
        Ok(match check.operator {
            ConstraintOperator::IsDistinctFrom | ConstraintOperator::IsNotDistinctFrom => {
                unreachable!("null-safe checks handled above")
            }
            ConstraintOperator::Eq => super::check_numbers::values_equal(value, &check.value),
            ConstraintOperator::NotEq => !super::check_numbers::values_equal(value, &check.value),
            ConstraintOperator::Lt => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_lt),
            ConstraintOperator::Lte => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_le),
            ConstraintOperator::Gt => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_gt),
            ConstraintOperator::Gte => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_ge),
            ConstraintOperator::Like => {
                let (Some(value), Some(expected)) = (value.as_str(), check.value.as_str()) else {
                    return Ok(false);
                };
                cassie_expressions::like::like_matches(value, expected)
                    .map_err(|error| CassieError::Execution(error.to_string()))?
            }
        })
    }

    fn compare_constraint_values(
        left: &serde_json::Value,
        right: &serde_json::Value,
    ) -> Option<std::cmp::Ordering> {
        match (left, right) {
            (serde_json::Value::Number(left), serde_json::Value::Number(right)) => {
                super::check_numbers::compare_numbers(left, right)
            }
            // Canonical timestamps are widened first so a CHECK bound written
            // as `...SSZ` compares by instant against fixed-width values.
            (serde_json::Value::String(left), serde_json::Value::String(right)) => Some(
                crate::types::temporal::timestamp_order_text(left)
                    .cmp(&crate::types::temporal::timestamp_order_text(right)),
            ),
            (serde_json::Value::Bool(left), serde_json::Value::Bool(right)) => {
                Some(left.cmp(right))
            }
            _ => None,
        }
    }

    fn validate_foreign_keys_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &serde_json::Value,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        let mut references = super::foreign_key_checks::ForeignKeyReferences::default();
        let schema = self.catalog.get_schema(collection);
        references.collect(collection, constraints, payload, schema.as_ref())?;
        self.validate_foreign_key_references(session, collection, &references)
    }

    pub(crate) fn find_document_id_by_fields(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        values: &[(&str, &serde_json::Value)],
        exclude_id: Option<&str>,
    ) -> Result<Option<String>, CassieError> {
        for document in self
            .scan_documents_batched_for_session(session, collection, 1024)?
            .into_iter()
            .flatten()
        {
            if exclude_id.is_some_and(|id| document.id == id) {
                continue;
            }

            if values
                .iter()
                .all(|(field, value)| document.payload.get(*field) == Some(*value))
            {
                return Ok(Some(document.id));
            }
        }

        Ok(None)
    }

    pub(crate) fn refresh_projection_metadata(&self, collection: &str) -> Result<(), CassieError> {
        if let Some(metadata) = self.midge.projection_metadata(collection)? {
            self.catalog
                .refresh_collection_projection_metadata(metadata);
        }
        Ok(())
    }
}
