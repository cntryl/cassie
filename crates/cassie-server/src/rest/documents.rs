use crate::app::Cassie;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use serde_json::Value;

fn resolve_collection(cassie: &Cassie, collection: &str) -> Result<String, CassieError> {
    cassie
        .catalog
        .get_schema(collection)
        .map(|schema| schema.collection)
        .ok_or_else(|| CassieError::CollectionNotFound(collection.to_string()))
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn create(cassie: &Cassie, collection: &str, body: &[u8]) -> Result<Value, CassieError> {
    create_with_cancellation(cassie, collection, body, &QueryCancellationHandle::new())
}

#[doc(hidden)]
pub fn create_with_cancellation(
    cassie: &Cassie,
    collection: &str,
    body: &[u8],
    cancellation: &QueryCancellationHandle,
) -> Result<Value, CassieError> {
    let controls = cassie
        .runtime()
        .query_controls_with_cancellation(std::time::Instant::now(), cancellation.clone());
    let parsed =
        cassie_runtime::accounted::json_arena::parse_value(body, &controls).map_err(|error| {
            match error {
                cassie_runtime::accounted::json_arena::ValueParseError::Invalid => {
                    CassieError::Parse(cassie_runtime::accounted::json_arena::syntax_error(body))
                }
                cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => error,
            }
        })?;
    let (mut document, parse_memory) = parsed.into_parts();
    let collection = resolve_collection(cassie, collection)?;
    each_json_field(cassie, &collection, &mut document, |document| {
        crate::types::json::stored_text(&document.to_string(), &document)
    });

    let id = cassie.ingest_document_with_cancellation(&collection, document, cancellation)?;
    drop(parse_memory);

    Ok(serde_json::json!({ "id": id }))
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn get(cassie: &Cassie, collection: &str, id: &str) -> Result<Value, CassieError> {
    let collection = resolve_collection(cassie, collection)?;
    let Some(document) = cassie.midge.get_document(&collection, id)? else {
        return Err(CassieError::NotFound("document not found".to_string()));
    };
    let mut payload = document.payload;
    each_json_field(cassie, &collection, &mut payload, |stored| {
        crate::types::json::stored_document(stored)
    });
    Ok(payload)
}

/// Converts the value of every `json` column of a document.
fn each_json_field(
    cassie: &Cassie,
    collection: &str,
    payload: &mut Value,
    convert: impl Fn(Value) -> Value,
) {
    let (Some(schema), Some(fields)) = (
        cassie.catalog.get_schema(collection),
        payload.as_object_mut(),
    ) else {
        return;
    };
    for field in schema.fields {
        if field.data_type == crate::types::DataType::Json {
            if let Some(value) = fields.get_mut(&field.name) {
                *value = convert(value.take());
            }
        }
    }
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn delete(cassie: &Cassie, collection: &str, id: &str) -> Result<Value, CassieError> {
    delete_with_cancellation(cassie, collection, id, &QueryCancellationHandle::new())
}

#[doc(hidden)]
pub fn delete_with_cancellation(
    cassie: &Cassie,
    collection: &str,
    id: &str,
    cancellation: &QueryCancellationHandle,
) -> Result<Value, CassieError> {
    let collection = resolve_collection(cassie, collection)?;
    let removed = cassie.delete_document_with_referential_actions(&collection, id, cancellation)?;

    Ok(serde_json::json!({"deleted": removed}))
}
