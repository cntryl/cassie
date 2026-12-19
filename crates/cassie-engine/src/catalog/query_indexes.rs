//! Query-index visibility for engine callers: scalar indexes over JSONB keys are
//! hidden from reads, judged by the engine's expression binder.

use std::sync::Arc;

use crate::catalog::{Catalog, IndexMeta};
use crate::midge::scalar_expression::catalog_expression_is_jsonb;

/// Engine-bound query index views of a [`Catalog`].
pub(crate) trait CatalogQueryIndexes {
    /// `collection`'s indexes that queries can read.
    fn list_query_indexes(&self, collection: &str) -> Arc<[IndexMeta]>;
    /// Whether `index` reads JSONB keys.
    fn index_has_jsonb_keys(&self, index: &IndexMeta) -> bool;
}

impl CatalogQueryIndexes for Catalog {
    fn list_query_indexes(&self, collection: &str) -> Arc<[IndexMeta]> {
        self.list_query_indexes_with(collection, catalog_expression_is_jsonb)
    }

    fn index_has_jsonb_keys(&self, index: &IndexMeta) -> bool {
        self.index_has_jsonb_keys_with(index, catalog_expression_is_jsonb)
    }
}
