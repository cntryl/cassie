//! Resolve which stored fields a document needs, and under which names, once per schema and
//! projection instead of once per row.

use std::{collections::HashSet, hash::BuildHasher};

use super::{active_lookup_keys, decode_field, names_for_field, RowBlobDecodeError};
use crate::row_blob::{RowBlobRecord, RowFieldMeta, RowSchema};

/// Decodes rows of one schema into JSON documents with a fixed projection.
///
/// Building the plan performs all name resolution, alias shadowing and projection matching.
/// [`RowDecodePlan::decode`] then only parses the row and decodes the planned fields.
#[derive(Debug, Clone)]
pub struct RowDecodePlan {
    fields: Vec<(RowFieldMeta, Vec<String>)>,
}

impl RowDecodePlan {
    /// Plans a decode of every active field, or of `projection` when one is given. With
    /// `aliases`, a historical name is also produced when no active field claims it.
    #[must_use]
    pub fn new<S: BuildHasher>(
        schema: &RowSchema,
        projection: Option<&HashSet<String, S>>,
        aliases: bool,
    ) -> Self {
        let active = active_lookup_keys(schema);
        let fields = schema
            .fields
            .iter()
            .filter_map(|field| {
                let names = names_for_field(field, projection, aliases, &active);
                (!names.is_empty()).then(|| (field.clone(), names))
            })
            .collect();
        Self { fields }
    }

    /// Decodes one stored row into a JSON document.
    ///
    /// # Errors
    /// Returns a codec error for malformed or schema-inconsistent row data, or forwards an
    /// error from the JSON decoder.
    pub fn decode<E>(
        &self,
        row: &[u8],
        decode_json: &impl Fn(&[u8]) -> Result<serde_json::Value, E>,
    ) -> Result<serde_json::Value, RowBlobDecodeError<E>> {
        let record = RowBlobRecord::parse(row)?;
        let mut object = serde_json::Map::new();
        for (field, names) in &self.fields {
            let Some(value) = decode_field(&record, field, decode_json)? else {
                continue;
            };
            if let Some((last, others)) = names.split_last() {
                for name in others {
                    object.insert(name.clone(), value.clone());
                }
                object.insert(last.clone(), value);
            }
        }
        Ok(serde_json::Value::Object(object))
    }
}
