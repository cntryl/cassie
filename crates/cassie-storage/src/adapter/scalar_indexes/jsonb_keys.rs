//! Exact equality carriers for JSONB scalar index components.

use std::io::Write;

use cassie_core::types::jsonb_key::Number;
use cassie_core::types::DataType;
use cassie_sql::catalog_declarations::IndexMeta;
use serde_json::Value;

use super::{CassieError, Midge, RowDecode, RowSchema};
use crate::adapter::key_encoding;
use crate::adapter::NativePublicationControlScope;

fn conversion_error(error: impl std::fmt::Display) -> CassieError {
    CassieError::Parse(format!("invalid JSONB index key: {error}"))
}

pub(crate) fn jsonb_component(value: &Value) -> Result<Value, CassieError> {
    // Native null is reserved for SQL NULL, including a missing JSONB field.
    // Every JSONB value, including JSON null, has a text carrier.
    exact_jsonb_index_key(value).map(Value::String)
}

/// Encode a JSONB document using the exact equality shared by index and transaction keys.
///
/// # Errors
///
/// Returns an error when the document cannot be encoded or the request is interrupted.
#[doc(hidden)]
pub fn exact_jsonb_index_key(value: &Value) -> Result<String, CassieError> {
    let mut output = Vec::new();
    append_document(&mut output, value)?;
    String::from_utf8(output).map_err(conversion_error)
}

pub(super) fn jsonb_expression_component(
    value: cassie_core::types::Value,
) -> Result<Value, CassieError> {
    match value {
        cassie_core::types::Value::Json(document) => jsonb_component(&document),
        cassie_core::types::Value::String(serialized) => {
            // SQL's expression executor renders JSONB as document text. A
            // Value::Json(String) above is already a decoded JSON string.
            let controls = NativePublicationControlScope::current_request_controls();
            let _decoded_memory = controls
                .as_ref()
                .map(|controls| {
                    let bytes = cassie_core::request::accounted::json::decoded_text_bytes(
                        serialized.as_bytes(),
                    )?;
                    controls.context().reserve_query_memory(bytes)
                })
                .transpose()?;
            NativePublicationControlScope::check_current()?;
            let document = serde_json::from_str(&serialized).map_err(conversion_error)?;
            jsonb_component(&document)
        }
        _ => Err(conversion_error("expected a JSONB expression document")),
    }
}

fn append_document(output: &mut Vec<u8>, value: &Value) -> Result<(), CassieError> {
    NativePublicationControlScope::check_current()?;
    match value {
        Value::Number(number) => {
            let number = Number::from_validated(number.as_str(), || {
                NativePublicationControlScope::check_current().map_err(KeyError::from)
            })
            .map_err(|error| error.0)?;
            output.extend_from_slice(number.canonical_json().as_bytes());
        }
        Value::Array(values) => {
            output.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(b',');
                }
                append_document(output, value)?;
            }
            output.push(b']');
        }
        Value::Object(fields) => {
            let mut ordered = fields.iter().collect::<Vec<_>>();
            // Equality requires consistent name ordering. Scalar index query
            // ordering is intentionally independent of this equality encoding.
            ordered.sort_unstable_by_key(|(name, _)| *name);
            output.push(b'{');
            for (index, (name, value)) in ordered.into_iter().enumerate() {
                if index != 0 {
                    output.push(b',');
                }
                serde_json::to_writer(output.by_ref(), name).map_err(conversion_error)?;
                output.push(b':');
                append_document(output, value)?;
            }
            output.push(b'}');
        }
        _ => serde_json::to_writer(output, value).map_err(conversion_error)?,
    }
    Ok(())
}

struct KeyError(CassieError);

impl From<CassieError> for KeyError {
    fn from(error: CassieError) -> Self {
        Self(error)
    }
}

impl From<cassie_core::types::extended::TypeInputError> for KeyError {
    fn from(error: cassie_core::types::extended::TypeInputError) -> Self {
        Self(conversion_error(error))
    }
}

pub(crate) fn is_jsonb_field(schema: &RowSchema, name: &str) -> bool {
    schema
        .active_field(name)
        .is_some_and(|field| field.data_type.flattened() == &DataType::Jsonb)
}

impl Midge {
    pub(super) fn rebuild_legacy_jsonb_index(
        &self,
        index: &IndexMeta,
        row_schema: &RowSchema,
    ) -> Result<(), CassieError> {
        let rows = self.scan_rows_for_rebuild(&index.collection, RowDecode::Full)?;
        let (relation_id, old_generation) = Self::scalar_index_storage_ids(index)?;
        let mut replacement = index.clone();
        replacement.use_exact_jsonb_keys();
        self.validate_unique_index_rows(&replacement, &rows)?;
        self.require_jsonb_index_key_layout()?;
        let generation = self.allocate_object_id()?;
        replacement.set_storage_ids(relation_id, generation);
        replacement
            .set_reservation_generation(generation)
            .map_err(CassieError::Parse)?;
        let mut tx = self.begin_data_rw_tx_for(&index.collection)?;
        for row in &rows {
            let hooks = self.value_hooks();
            let owner = Self::write_prepared_scalar_index_row(
                &mut tx,
                &replacement,
                row,
                row_schema,
                &hooks,
            )?;
            if let Some(owner) = owner {
                return Err(self.duplicate_key_of(&replacement, row_schema, &owner, None));
            }
        }
        Self::delete_keys_with_prefix(
            &mut tx,
            Self::scalar_index_data_prefix(relation_id, old_generation),
        )?;
        Self::delete_keys_with_prefix(
            &mut tx,
            key_encoding::unique_index_reservation_prefix_for(
                &index.collection,
                index
                    .reservation_identity_details()
                    .map_err(CassieError::Parse)?,
            ),
        )?;
        tx.put(
            Midge::index_key(&index.collection, &index.name),
            serde_json::to_vec(&replacement)
                .map_err(|error| CassieError::Parse(error.to_string()))?,
            None,
        )
        .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    pub(in crate::adapter) fn prepare_exact_jsonb_index_layout(
        &self,
        index: &IndexMeta,
    ) -> Result<(), CassieError> {
        if index.jsonb_key_version() == Some("1") {
            let rows = self.scan_rows_for_rebuild(&index.collection, RowDecode::Full)?;
            self.validate_unique_index_rows_with(
                index,
                &rows,
                self.value_hooks().duplicate_index_diagnostic,
            )?;
            self.require_jsonb_index_key_layout()?;
        }
        Ok(())
    }

    pub(crate) fn has_jsonb_scalar_key(
        &self,
        index: &IndexMeta,
        schema: &RowSchema,
    ) -> Result<bool, CassieError> {
        if !Self::scalar_index_supports_storage(index) {
            return Ok(false);
        }
        if index
            .normalized_fields()
            .iter()
            .any(|field| is_jsonb_field(schema, field))
        {
            return Ok(true);
        }
        for raw in &index.expressions {
            if (self.value_hooks().scalar_expression_is_jsonb)(raw, schema)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn configure_jsonb_unique_index(
        &self,
        index: &mut IndexMeta,
        schema: &RowSchema,
    ) -> Result<(), CassieError> {
        if index.unique && self.has_jsonb_scalar_key(index, schema)? {
            index.use_exact_jsonb_keys();
        }
        Ok(())
    }

    /// Whether the recorded generation can supply JSONB uniqueness claims.
    /// # Errors
    /// Returns an error for an unrecognized persisted key version or schema.
    #[doc(hidden)]
    pub fn legacy_jsonb_unique_index(
        &self,
        index: &IndexMeta,
        schema: &RowSchema,
    ) -> Result<bool, CassieError> {
        match index.jsonb_key_version() {
            Some("1") => Ok(false),
            None => Ok(index.unique && self.has_jsonb_scalar_key(index, schema)?),
            Some(version) => Err(CassieError::Unsupported(format!(
                "unrecognized JSONB index key version '{version}' for '{}'",
                index.name
            ))),
        }
    }

    pub(crate) fn require_current_jsonb_unique_index(
        &self,
        index: &IndexMeta,
        schema: &RowSchema,
    ) -> Result<(), CassieError> {
        if self.legacy_jsonb_unique_index(index, schema)? {
            return Err(CassieError::LegacyJsonbIndex(index.name.clone()));
        }
        Ok(())
    }
}
