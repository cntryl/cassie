pub use cassie_core::catalog::declarations::IndexKind;
pub use cassie_core::catalog::storage_metadata::{
    ColumnBatchChunkMeta, ColumnBatchFieldSummary, ColumnBatchMetadata, ColumnBatchNumericSum,
    ColumnBatchRow, ColumnBatchSegmentMeta,
};

#[cfg(test)]
#[path = "indexes_identity_tests.rs"]
mod identity_tests;

pub use cassie_sql::catalog_declarations::{
    IndexMeta, ReservationIdentity, UniqueViolationDetails,
};

/// Engine error and catalog identity operations kept outside the SQL crate.
pub(crate) trait EngineIndexMetaExt {
    #[cfg(test)]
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
    pub(crate) fn index_has_jsonb_keys(&self, index: &IndexMeta) -> bool {
        if index.kind != IndexKind::Scalar {
            return false;
        }
        if index.jsonb_key_version().is_some()
            || index.normalized_fields().iter().any(|field| {
                self.field_type(&index.collection, field)
                    .is_some_and(|kind| kind.flattened() == &crate::types::DataType::Jsonb)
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
        let schema = crate::types::Schema {
            fields: schema
                .fields
                .into_iter()
                .map(|field| crate::types::FieldSchema {
                    name: field.name,
                    data_type: field.data_type,
                    nullable: true,
                })
                .collect(),
        };
        index.expressions.iter().any(|raw| {
            crate::midge::scalar_expression::catalog_expression_is_jsonb(raw, &schema)
                .unwrap_or(true)
        })
    }

    /// `collection`'s indexes that queries can read: all but scalar indexes
    /// over JSONB keys, by index name.
    pub(crate) fn list_query_indexes(&self, collection: &str) -> std::sync::Arc<[IndexMeta]> {
        self.memoized_query_indexes(collection, || {
            let mut indexes = self.list_indexes(collection);
            indexes.retain(|index| !self.index_has_jsonb_keys(index));
            indexes
        })
    }
}
