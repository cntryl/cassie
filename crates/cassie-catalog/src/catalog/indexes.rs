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

/// Engine error and catalog identity operations kept outside the SQL crate.
pub trait EngineIndexMetaExt {
    #[cfg(test)]
    /// Captures the index reservation identity used by test hooks.
    ///
    /// # Errors
    /// Returns a catalog or resource accounting error.
    fn reservation_identity(&self) -> Result<ReservationIdentity<'_>, cassie_runtime::CassieError>;
    fn unique_violation(&self, collection: &str) -> cassie_runtime::CassieError;
}

impl EngineIndexMetaExt for IndexMeta {
    #[cfg(test)]
    fn reservation_identity(&self) -> Result<ReservationIdentity<'_>, cassie_runtime::CassieError> {
        self.reservation_identity_details()
            .map_err(cassie_runtime::CassieError::Parse)
    }

    fn unique_violation(&self, collection: &str) -> cassie_runtime::CassieError {
        let details = self.unique_violation_details(collection);
        cassie_runtime::CassieError::UniqueViolation {
            table: details.table,
            column: details.column,
            constraint: details.constraint,
        }
    }
}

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
    /// over JSONB keys, by index name.
    pub fn list_query_indexes_with(
        &self,
        collection: &str,
        expression_is_jsonb: impl Fn(&str, &Schema) -> Result<bool, CassieError>,
    ) -> std::sync::Arc<[IndexMeta]> {
        self.memoized_query_indexes(collection, || {
            let mut indexes = self.list_indexes(collection);
            indexes.retain(|index| !self.index_has_jsonb_keys_with(index, &expression_is_jsonb));
            indexes
        })
    }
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
