use cassie_catalog::{CollectionSchema, FieldMeta};
/// The declared schema of a built-in `information_schema`/`pg_catalog`
/// view, so Describe and execution type its columns identically.
#[must_use]
pub(crate) fn virtual_view(collection: &str) -> Option<CollectionSchema> {
    let fields = crate::catalog::virtual_views::schema(collection)?;
    Some(CollectionSchema {
        collection: collection.to_string(),
        fields: fields
            .into_iter()
            .map(|(name, data_type)| FieldMeta {
                name,
                data_type,
                domain: None,
                is_indexed: false,
                boost: None,
            })
            .collect(),
    })
}
