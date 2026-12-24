pub use cassie_core::catalog::declarations::IndexKind;
pub use cassie_core::catalog::storage_metadata::{
    ColumnBatchChunkMeta, ColumnBatchFieldSummary, ColumnBatchMetadata, ColumnBatchNumericSum,
    ColumnBatchRow, ColumnBatchSegmentMeta,
};
use cassie_core::types::Schema;
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "indexes_identity_tests.rs"]
mod identity_tests;

pub use cassie_sql::catalog_declarations::{
    IndexMeta, ReservationIdentity, UniqueViolationDetails,
};

impl super::Catalog {
    /// Whether `index` reads JSONB keys, judging expression indexes with `expression_is_jsonb`.
    pub fn index_has_jsonb_keys_with(
        &self,
        index: &IndexMeta,
        expression_is_jsonb: impl Fn(&str, &Schema) -> Result<bool, CassieError>,
    ) -> bool {
        if index.kind != IndexKind::Scalar {
            return false;
        }
        if index.jsonb_key_version().is_some()
            || index.normalized_fields().iter().any(|field| {
                self.field_type(&index.collection, field)
                    .is_some_and(|kind| kind.flattened() == &cassie_core::types::DataType::Jsonb)
            })
        {
            return true;
        }
        if index.expressions.is_empty() {
            return false;
        }
        let Some(schema) = self.get_schema(&index.collection) else {
            return true;
        };
        let schema = cassie_core::types::Schema {
            fields: schema
                .fields
                .into_iter()
                .map(|field| cassie_core::types::FieldSchema {
                    name: field.name,
                    data_type: field.data_type,
                    nullable: true,
                })
                .collect(),
        };
        index
            .expressions
            .iter()
            .any(|raw| expression_is_jsonb(raw, &schema).unwrap_or(true))
    }

    /// `collection`'s indexes that queries can read: all but scalar indexes
    /// over JSONB keys and outdated ones, by index name.
    pub fn list_query_indexes_with(
        &self,
        collection: &str,
        expression_is_jsonb: impl Fn(&str, &Schema) -> Result<bool, CassieError>,
    ) -> std::sync::Arc<[IndexMeta]> {
        self.memoized_query_indexes(collection, || {
            let mut indexes = self.list_indexes(collection);
            indexes.retain(|index| {
                !is_unused(index) && !self.index_has_jsonb_keys_with(index, &expression_is_jsonb)
            });
            indexes
        })
    }
}

/// Whether the entries of `index` cannot be trusted. An index whose definition
/// this version does not admit stays listed, so that binding reports it.
fn is_unused(index: &IndexMeta) -> bool {
    index.is_outdated()
        && cassie_sql::definition_guard::index(
            index.definition_semantics_version,
            &index.expressions,
            index.predicate.as_deref(),
        )
        .is_ok()
}

/// The catalog OID of an index, preserving the assigned identity across a rename.
///
/// This is the single rule for index OIDs: the persisted `catalog_oid` when one
/// is assigned, otherwise the stable hash of `collection.name`.
#[must_use]
pub fn catalog_index_oid(index: &IndexMeta) -> u32 {
    index.catalog_oid().unwrap_or_else(|| {
        cassie_core::catalog::object_identity::stable_index_oid(&format!(
            "{}.{}",
            index.collection, index.name
        ))
    })
}
