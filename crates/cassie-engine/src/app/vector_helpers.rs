use super::{CmpOrdering, CollectionSchema, DistanceMetric, DocumentRef, Value, Vector};
use cassie_runtime::ColumnMeta;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ScoredVectorCandidate {
    pub(super) distance: f64,
    pub(super) id: String,
}

impl ScoredVectorCandidate {
    pub(super) fn is_better_than(&self, other: &Self) -> bool {
        compare_scored_vector_candidates(self, other) == CmpOrdering::Less
    }
}

impl Eq for ScoredVectorCandidate {}

impl PartialOrd for ScoredVectorCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScoredVectorCandidate {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        compare_scored_vector_candidates(self, other)
    }
}

pub(super) fn compare_scored_vector_candidates(
    left: &ScoredVectorCandidate,
    right: &ScoredVectorCandidate,
) -> CmpOrdering {
    left.distance
        .total_cmp(&right.distance)
        .then_with(|| left.id.cmp(&right.id))
}

pub(super) fn vector_distance_for_metric(
    metric: DistanceMetric,
    query: &[f32],
    target: &[f32],
) -> f64 {
    if query.is_empty() || target.is_empty() || query.len() != target.len() {
        return f64::INFINITY;
    }

    match metric {
        DistanceMetric::Cosine => crate::vector::cosine_distance(query, target),
        DistanceMetric::L2 => crate::vector::l2_distance(query, target),
        DistanceMetric::Dot => crate::vector::dot_distance(query, target),
    }
}

pub(super) fn vector_from_json(value: &serde_json::Value) -> Option<Vec<f32>> {
    let values = value.as_array()?;
    let mut vector = Vec::with_capacity(values.len());
    for value in values {
        let parsed = value.as_f64()?.to_string().parse::<f32>().ok()?;
        vector.push(parsed);
    }
    Some(vector)
}

/// The leading column carries the internal row identity. It is labeled with
/// the legacy `id` alias when the schema declares no `id` of its own, and
/// with the reserved `_id` otherwise, so a declared `id` column is returned
/// as an ordinary field instead of being shadowed by the identity.
pub(super) fn vector_search_columns(schema: &CollectionSchema) -> Vec<ColumnMeta> {
    use crate::types::row_identity::{
        is_row_identity_column, LEGACY_ID_COLUMN, ROW_IDENTITY_COLUMN,
    };
    let identity_label = if schema.declares_id() {
        ROW_IDENTITY_COLUMN
    } else {
        LEGACY_ID_COLUMN
    };
    let mut columns = Vec::with_capacity(schema.fields.len() + 1);
    columns.push(ColumnMeta::from_data_type(
        identity_label.to_string(),
        &crate::types::DataType::Text,
    ));
    for field in &schema.fields {
        if !is_row_identity_column(&field.name) {
            columns.push(ColumnMeta::from_data_type(
                field.name.clone(),
                &field.data_type,
            ));
        }
    }
    columns
}

pub(super) fn vector_search_row(schema: &CollectionSchema, document: DocumentRef) -> Vec<Value> {
    let mut row = Vec::with_capacity(schema.fields.len() + 1);
    row.push(Value::String(document.id));
    for field in &schema.fields {
        if crate::types::row_identity::is_row_identity_column(&field.name) {
            continue;
        }
        let value = document
            .payload
            .get(&field.name)
            .map_or(Value::Null, |value| {
                json_to_query_value(value, &field.data_type)
            });
        row.push(value);
    }
    row
}

pub(super) fn json_to_query_value(
    value: &serde_json::Value,
    data_type: &crate::types::DataType,
) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    if matches!(data_type, crate::types::DataType::Vector(_)) {
        return vector_from_json(value)
            .map_or(Value::Null, |vector| Value::Vector(Vector::new(vector)));
    }
    if let Some(value) = value.as_str() {
        return Value::String(value.to_string());
    }
    if let Some(value) = value.as_bool() {
        return Value::Bool(value);
    }
    if let Some(value) = value.as_i64() {
        return Value::Int64(value);
    }
    if let Some(value) = value.as_u64().and_then(|value| i64::try_from(value).ok()) {
        return Value::Int64(value);
    }
    if let Some(value) = value.as_f64() {
        return Value::Float64(value);
    }
    Value::Json(value.clone())
}

pub(super) fn project_payload_fields(
    payload: &serde_json::Value,
    fields: &[String],
) -> serde_json::Value {
    let Some(object) = payload.as_object() else {
        return serde_json::Value::Object(serde_json::Map::new());
    };

    let mut projected = serde_json::Map::new();
    for field in fields {
        // A name that needs quotes comes as a reference to the stored name.
        let stored = object.get_key_value(field).or_else(|| {
            let reference = crate::sql::ColumnIdentifierPath::parse(field).ok()?;
            object.get_key_value(&reference.declared_name())
        });
        if let Some((name, value)) = stored {
            projected.insert(name.clone(), value.clone());
        }
    }

    serde_json::Value::Object(projected)
}

#[cfg(test)]
mod tests {
    use super::{project_payload_fields, vector_search_columns, vector_search_row};
    use crate::types::{DataType, Value};
    use cassie_catalog::{CollectionSchema, FieldMeta};
    use cassie_storage::adapter::DocumentRef;

    fn schema(fields: &[(&str, DataType)]) -> CollectionSchema {
        CollectionSchema {
            collection: "docs".to_string(),
            fields: fields
                .iter()
                .map(|(name, data_type)| FieldMeta {
                    name: (*name).to_string(),
                    data_type: data_type.clone(),
                    domain: None,
                    is_indexed: false,
                    boost: None,
                })
                .collect(),
        }
    }

    #[test]
    fn should_project_the_stored_fields_that_quoted_references_name() {
        // Arrange
        let payload = serde_json::json!({"Body": "One", "body": "one", "a.b": "dot", "n": 1});
        let fields = ["\"Body\"", "\"a.b\"", "n", "_id"].map(str::to_owned);

        // Act
        let projected = project_payload_fields(&payload, &fields);

        // Assert
        assert_eq!(
            projected,
            serde_json::json!({"Body": "One", "a.b": "dot", "n": 1})
        );
    }

    #[test]
    fn should_keep_declared_id_beside_row_identity_in_vector_search_rows() {
        // Arrange
        let schema = schema(&[("ID", DataType::Int), ("title", DataType::Text)]);
        let document = DocumentRef {
            id: "row-1".to_string(),
            payload: serde_json::json!({"ID": 42, "title": "alpha"}),
        };

        // Act
        let columns = vector_search_columns(&schema)
            .into_iter()
            .map(|column| column.name)
            .collect::<Vec<_>>();
        let row = vector_search_row(&schema, document);

        // Assert
        assert_eq!(columns, vec!["_id", "ID", "title"]);
        assert_eq!(
            row,
            vec![
                Value::String("row-1".to_string()),
                Value::Int64(42),
                Value::String("alpha".to_string()),
            ]
        );
    }

    #[test]
    fn should_label_row_identity_as_id_without_a_declared_id() {
        // Arrange
        let schema = schema(&[("title", DataType::Text)]);
        let document = DocumentRef {
            id: "row-1".to_string(),
            payload: serde_json::json!({"title": "alpha"}),
        };

        // Act
        let columns = vector_search_columns(&schema)
            .into_iter()
            .map(|column| column.name)
            .collect::<Vec<_>>();
        let row = vector_search_row(&schema, document);

        // Assert
        assert_eq!(columns, vec!["id", "title"]);
        assert_eq!(
            row,
            vec![
                Value::String("row-1".to_string()),
                Value::String("alpha".to_string()),
            ]
        );
    }
}
