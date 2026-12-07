//! Exact equality carriers for JSONB scalar index components.

use std::io::Write;

use cassie_core::types::jsonb_key::Number;
use cassie_core::types::DataType;
use cassie_sql::catalog_declarations::IndexMeta;
use serde_json::Value;

use super::{CassieError, Midge, RowSchema};
use crate::adapter::NativePublicationControlScope;

fn conversion_error(error: impl std::fmt::Display) -> CassieError {
    CassieError::Parse(format!("invalid JSONB index key: {error}"))
}

pub(crate) fn jsonb_component(value: &Value) -> Result<Value, CassieError> {
    let mut output = Vec::new();
    append_document(&mut output, value)?;
    // Native null is reserved for SQL NULL, including a missing JSONB field.
    // Every JSONB value, including JSON null, has a text carrier.
    String::from_utf8(output)
        .map(Value::String)
        .map_err(conversion_error)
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
            ordered.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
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
    schema.fields.iter().any(|field| {
        !field.retired && field.name == name && field.data_type.flattened() == &DataType::Jsonb
    })
}

impl Midge {
    pub(super) fn has_jsonb_scalar_query_key(
        &self,
        index: &IndexMeta,
    ) -> Result<bool, CassieError> {
        // Ordinary scalar seeks do not load the row schema when the cached SQL
        // schema and key shape rule out JSONB.
        if index.expressions.is_empty()
            && !self
                .collection_schema(&index.collection)
                .is_some_and(|schema| {
                    schema
                        .fields
                        .iter()
                        .any(|field| field.data_type.flattened() == &DataType::Jsonb)
                })
        {
            return Ok(false);
        }
        self.has_jsonb_scalar_key(index, &self.row_schema(&index.collection)?)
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
