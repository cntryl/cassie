use crate::app::Cassie;
use crate::embeddings::DistanceMetric;
use crate::rest::query::RestQueryResult;
use cassie_runtime::CassieError;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SearchRequest {
    pub field: String,
    pub query: String,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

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
pub fn vector_search(
    cassie: &Cassie,
    collection: &str,
    body: &[u8],
) -> Result<RestQueryResult, CassieError> {
    vector_search_converted(cassie, collection, body, |result, _| Ok(result))
}

pub(crate) fn vector_search_converted<T>(
    cassie: &Cassie,
    collection: &str,
    body: &[u8],
    convert: impl FnOnce(
        RestQueryResult,
        &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<T, CassieError>,
) -> Result<T, CassieError> {
    let request: SearchRequest =
        serde_json::from_slice(body).map_err(|error| CassieError::Parse(error.to_string()))?;

    let metric = request
        .metric
        .as_deref()
        .and_then(|metric| metric.parse::<DistanceMetric>().ok());
    let requested_metric = request.metric.as_deref();

    if let Some(requested_metric) = requested_metric {
        if metric.is_none() {
            return Err(CassieError::InvalidEmbedding(format!(
                "unsupported metric '{requested_metric}'. expected cosine/l2/dot"
            )));
        }
    }

    let limit = request.limit.unwrap_or(10);
    let offset = request.offset.unwrap_or(0);
    let collection = resolve_collection(cassie, collection)?;

    cassie.run_controlled_vector_search(
        crate::app::VectorSearchInput {
            collection: &collection,
            vector_field: &request.field,
            query: &request.query,
            metric,
            limit,
            offset,
        },
        |result, controls| {
            let result = RestQueryResult::try_from_result_with_controls(result, controls)?;
            convert(result, controls)
        },
    )
}
