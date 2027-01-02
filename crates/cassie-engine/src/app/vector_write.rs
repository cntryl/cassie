use crate::embeddings::{Embedding, VectorIndexRecord};

use super::{Cassie, CassieSession};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

#[path = "vector_write/requests.rs"]
pub(crate) mod requests;
use requests::Lookup;

impl Cassie {
    pub(crate) fn apply_vector_indexes(
        &self,
        _collection: &str,
        payload: &mut serde_json::Value,
        indexes: &[VectorIndexRecord],
    ) -> Result<(), CassieError> {
        let object = payload.as_object_mut().ok_or_else(|| {
            CassieError::InvalidEmbedding("document payload must be a JSON object".to_string())
        })?;

        for index in indexes {
            if index.source_field != index.field {
                self.validate_embedding_compatibility(index, None)?;
            }

            // An embedding the caller supplied is stored as written; the provider only
            // derives a value for a row that arrives without one.
            if object
                .get(&index.field)
                .is_some_and(|value| !value.is_null())
            {
                continue;
            }

            // An omitted or NULL source column leaves the embedding absent.
            let Some(source_value) = object
                .get(&index.source_field)
                .filter(|value| !value.is_null())
            else {
                continue;
            };

            let embedding = self.embed_source_value(index, source_value)?;
            object.insert(index.field.clone(), embedding);
        }

        Ok(())
    }

    /// Derives the JSON embedding array a vector index stores for a source value.
    pub(super) fn embed_source_value(
        &self,
        index: &VectorIndexRecord,
        source_value: &serde_json::Value,
    ) -> Result<serde_json::Value, CassieError> {
        let source = source_value
            .as_str()
            .map_or_else(|| source_value.to_string(), str::to_string);
        let embedding = match requests::look_up(&source) {
            Lookup::Ready(embedding) => embedding,
            Lookup::Requested => requests::placeholder(index),
            Lookup::Direct => {
                let controls =
                    crate::midge::adapter::PublicationControlScope::current_query_controls();
                self.request_embeddings(&[source], controls.as_ref())?
                    .remove(0)
            }
        };
        Self::validate_embedding_payload(index, &embedding)?;
        Ok(serde_json::Value::Array(
            embedding
                .values
                .into_iter()
                .map(serde_json::Value::from)
                .collect(),
        ))
    }

    /// One embedding for each of `texts`. The provider divides them into requests
    /// of its batch size.
    fn request_embeddings(
        &self,
        texts: &[String],
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Vec<Embedding>, CassieError> {
        let provider = &self.embedding_provider;
        let embeddings = match controls {
            Some(controls) => {
                provider.embed_documents_with_interruption(texts, controls.interruption())
            }
            None => provider.embed_documents(texts),
        }
        .map_err(CassieError::from)?;
        if embeddings.len() != texts.len() {
            return Err(CassieError::InvalidEmbedding(format!(
                "expected {} document embeddings, provider returned {}",
                texts.len(),
                embeddings.len()
            )));
        }
        Ok(embeddings)
    }

    /// Drops derived embeddings that an UPDATE made stale.
    ///
    /// `payload` is the merged row. When `assigned` names a vector index's source
    /// column but not its embedding column, the carried-over embedding was derived
    /// from the previous source text, so it is removed and `apply_vector_indexes`
    /// derives a fresh one (or leaves it NULL when the source is now NULL). A
    /// generated source column is never assigned a text, so its new value decides.
    pub(crate) fn discard_stale_vector_embeddings<'a>(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &mut serde_json::Value,
        assigned: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), CassieError> {
        let assigned = assigned.into_iter().collect::<Vec<_>>();
        for index in self.catalog.list_vector_indexes(collection) {
            if index.source_field == index.field || assigned.contains(&index.field.as_str()) {
                continue;
            }
            let is_stale = assigned.contains(&index.source_field.as_str())
                || self.generated_value_changes(
                    session,
                    collection,
                    &index.source_field,
                    payload,
                )?;
            if let Some(object) = payload.as_object_mut().filter(|_| is_stale) {
                object.remove(&index.field);
            }
        }
        Ok(())
    }

    /// Whether the write of `payload` gives the generated column `field` another
    /// value than the one that `payload` still has from the stored row. `false`
    /// for a column that is not generated.
    fn generated_value_changes(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        field: &str,
        payload: &mut serde_json::Value,
    ) -> Result<bool, CassieError> {
        let definition = self.write_definition(session, collection);
        let rule = definition
            .constraints
            .iter()
            .find(|constraint| constraint.generated.is_some() && constraint.field == field);
        let (Some(schema), Some(rule)) = (definition.schema.as_ref(), rule) else {
            return Ok(false);
        };
        // The expression reads the values in the form in which they are stored.
        Self::canonicalize_document(collection, schema, payload)?;
        let Some(object) = payload.as_object() else {
            return Ok(false);
        };
        let value = Self::generated_value(schema, rule, object)?;
        let stored = object.get(field).filter(|value| !value.is_null());
        Ok(value.as_ref().filter(|value| !value.is_null()) != stored)
    }
}
