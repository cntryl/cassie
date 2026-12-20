use cassie_catalog::{virtual_view_schema, CollectionSchema};

/// The declared schema of a built-in `information_schema`/`pg_catalog`
/// view, so Describe and execution type its columns identically.
#[must_use]
pub(crate) fn virtual_view(collection: &str) -> Option<CollectionSchema> {
    crate::catalog::virtual_views::schema(collection)
        .map(|fields| virtual_view_schema(collection, fields))
}
