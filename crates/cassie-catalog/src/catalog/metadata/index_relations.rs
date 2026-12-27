use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Catalog;
use crate::catalog::{
    canonical_relation_name, local_name, name_matches, parse_name, CollectionMeta, IndexMeta,
    ParsedName, RelationId,
};

pub(super) fn rename_scoped_index_name(
    current_collection: &str,
    next_collection: &str,
    index_name: &str,
) -> String {
    let Some(current) = RelationId::parse_canonical(current_collection) else {
        return index_name.to_string();
    };
    let Some(next) = RelationId::parse_canonical(next_collection) else {
        return index_name.to_string();
    };
    let Some(index) = RelationId::parse_canonical(index_name) else {
        return index_name.to_string();
    };
    if index.database.eq_ignore_ascii_case(&current.database)
        && index.schema.eq_ignore_ascii_case(&current.schema)
    {
        canonical_relation_name(&next.database, &next.schema, &index.name)
    } else {
        index_name.to_string()
    }
}

impl Catalog {
    #[must_use]
    pub fn is_published_in_postgresql_catalogs(
        &self,
        index: &IndexMeta,
        database: Option<&str>,
    ) -> bool {
        match &index.kind {
            crate::catalog::IndexKind::Scalar
            | crate::catalog::IndexKind::FullText
            | crate::catalog::IndexKind::Hybrid => true,
            crate::catalog::IndexKind::Vector => {
                let Some(access_method_object_id) = database
                    .and_then(|database| self.get_extension(database, "vector"))
                    .and_then(|extension| extension.vector_catalog_identities)
                    .and_then(|identities| match index.access_method() {
                        "hnsw" => Some(identities.hnsw.access_method),
                        "ivfflat" => Some(identities.ivfflat.access_method),
                        _ => None,
                    })
                else {
                    return false;
                };
                cassie_core::catalog::object_identity::normal_oid(access_method_object_id).is_some()
            }
            crate::catalog::IndexKind::Column | crate::catalog::IndexKind::TimeSeries => false,
        }
    }

    pub fn is_sql_materialized_view(&self, relation: &str) -> bool {
        self.get_materialized_projection(relation)
            .and_then(|projection| projection.materialized)
            .as_ref()
            .is_some_and(crate::catalog::is_sql_materialized_view)
    }

    /// The collections that PostgreSQL's catalogs list as tables: all but the
    /// ones that hold the rows of a materialized view.
    #[must_use]
    pub fn list_table_collections_canonical(&self) -> Vec<CollectionMeta> {
        let view_storage = self
            .list_projection_metadata()
            .into_iter()
            .filter_map(|projection| {
                let materialized = projection
                    .materialized
                    .filter(crate::catalog::is_sql_materialized_view)?;
                Some(
                    projection
                        .versions
                        .into_iter()
                        .map(|version| version.output_collection)
                        .chain([materialized.output_collection]),
                )
            })
            .flatten()
            .collect::<HashSet<_>>();
        let mut collections = self.list_collections_canonical();
        collections.retain(|collection| !view_storage.contains(&collection.name));
        collections
    }

    pub fn materialized_view_output_collection(&self, relation: &str) -> Option<String> {
        let projection = self.get_materialized_projection(relation)?;
        projection
            .materialized
            .as_ref()
            .is_some_and(crate::catalog::is_sql_materialized_view)
            .then(|| projection.active_output_collection().map(str::to_string))
            .flatten()
    }

    pub fn logical_indexes_snapshot(&self) -> Vec<IndexMeta> {
        let mut out = Vec::new();
        for mut index in self.all_indexes_snapshot() {
            let Some(projection) = self.materialized_projection_for_output(&index.collection)
            else {
                out.push(index);
                continue;
            };
            let is_sql_view = projection
                .materialized
                .as_ref()
                .is_some_and(crate::catalog::is_sql_materialized_view);
            if !is_sql_view {
                out.push(index);
                continue;
            }
            if projection.active_output_collection() == Some(index.collection.as_str()) {
                index.collection = projection.collection;
                out.push(index);
            }
        }
        sort_indexes(&mut out);
        out.dedup();
        out
    }

    #[must_use]
    pub fn has_relation_index_history(&self, relation: &str) -> bool {
        if self
            .logical_indexes_snapshot()
            .iter()
            .any(|index| index.collection.eq_ignore_ascii_case(relation))
        {
            return true;
        }
        let metadata_relation = self
            .materialized_view_output_collection(relation)
            .unwrap_or_else(|| relation.to_owned());
        self.get_collection(&metadata_relation)
            .is_some_and(|metadata| metadata.has_ever_had_indexes)
    }

    fn resolve_index_oid(
        indexes: &HashMap<String, IndexMeta>,
        key: &str,
        metadata: &IndexMeta,
    ) -> u32 {
        indexes
            .get(key)
            .and_then(IndexMeta::catalog_oid)
            .unwrap_or_else(|| {
                let candidate = crate::catalog::indexes::catalog_index_oid(metadata);
                cassie_core::catalog::object_identity::available_legacy_index_oid(
                    candidate,
                    |oid| {
                        indexes
                            .values()
                            .any(|index| index.catalog_oid() == Some(oid))
                    },
                )
            })
    }

    #[must_use]
    pub fn legacy_index_oid_for_registration(&self, metadata: &IndexMeta) -> u32 {
        let indexes = self.state.objects().indexes.read();
        let key = Self::index_key(&metadata.collection, &metadata.name);
        Self::resolve_index_oid(&indexes, &key, metadata)
    }

    pub fn registered_index_oids(&self) -> HashSet<u32> {
        self.state
            .objects()
            .indexes
            .read()
            .values()
            .filter_map(IndexMeta::catalog_oid)
            .collect()
    }

    pub fn register_index(&self, mut metadata: IndexMeta) {
        let mut indexes = self.state.objects().indexes.write();
        let key = Self::index_key(&metadata.collection, &metadata.name);
        if metadata.catalog_oid().is_none() {
            let oid = Self::resolve_index_oid(&indexes, &key, &metadata);
            metadata.set_catalog_oid_if_missing(oid);
        }
        indexes.insert(key, metadata);
        self.bump_version();
    }

    pub fn unregister_index(&self, collection: &str, name: &str) {
        let collection = self
            .materialized_view_output_collection(collection)
            .unwrap_or_else(|| collection.to_string());
        let mut indexes = self.state.objects().indexes.write();
        let key = Self::index_key(&collection, name);
        let removed = if indexes.remove(&key).is_none() {
            let matching_key = indexes
                .iter()
                .find(|(_, index)| {
                    name_matches(&index.collection, &collection) && name_matches(&index.name, name)
                })
                .map(|(stored_key, _)| stored_key.clone());
            if let Some(stored_key) = matching_key {
                indexes.remove(&stored_key);
                true
            } else {
                false
            }
        } else {
            true
        };
        drop(indexes);
        if removed {
            let mut collections = self.state.collections().write();
            let stored_name = collections
                .keys()
                .find(|stored| name_matches(stored, &collection))
                .cloned();
            if let Some(stored_name) = stored_name {
                if let Some(metadata) = collections.get_mut(&stored_name) {
                    metadata.has_ever_had_indexes = true;
                }
            }
        }
        self.bump_version();
    }

    #[must_use]
    pub fn get_index(&self, collection: &str, name: &str) -> Option<IndexMeta> {
        let lookup_collection = self
            .materialized_view_output_collection(collection)
            .unwrap_or_else(|| collection.to_string());
        let indexes = self.state.objects().indexes.read();
        indexes
            .get(&Self::index_key(&lookup_collection, name))
            .cloned()
            .or_else(|| {
                indexes
                    .values()
                    .find(|index| {
                        name_matches(&index.collection, &lookup_collection)
                            && name_matches(&index.name, name)
                    })
                    .cloned()
            })
            .map(|metadata| {
                if !self.is_sql_materialized_view(collection)
                    && matches!(parse_name(collection), Ok(ParsedName::Unqualified(_)))
                {
                    let mut display = metadata;
                    display.collection = local_name(&display.collection);
                    display
                } else {
                    metadata
                }
            })
    }

    #[must_use]
    pub fn contains_index_read_identity(&self, current: &Self, index: &IndexMeta) -> bool {
        let collection_id = |catalog: &Self| {
            catalog
                .state
                .collections()
                .read()
                .values()
                .find(|collection| name_matches(&collection.name, &index.collection))
                .map(|collection| collection.storage_id)
                .filter(|identity| *identity != 0)
        };
        let Some(current_relation) = collection_id(current) else {
            return false;
        };
        if collection_id(self) != Some(current_relation) {
            return false;
        }
        self.state.objects().indexes.read().values().any(|stored| {
            name_matches(&stored.collection, &index.collection)
                && name_matches(&stored.name, &index.name)
                && stored.read_definition_matches(index)
                && match (index.relation_id(), index.storage_id()) {
                    (Some(relation), Some(storage)) => {
                        relation == current_relation
                            && stored.relation_id() == Some(relation)
                            && stored.storage_id() == Some(storage)
                    }
                    // SQL's logical cache can omit IDs. The existing native
                    // resolver then takes both IDs from retained Data metadata.
                    _ => true,
                }
        })
    }

    #[must_use]
    pub fn list_indexes(&self, collection: &str) -> Vec<IndexMeta> {
        let lookup_collection = self
            .materialized_view_output_collection(collection)
            .unwrap_or_else(|| collection.to_string());
        self.raw_indexes_for_collection(&lookup_collection).to_vec()
    }

    /// Look up the index owner directly, without resolving a projection alias.
    pub(super) fn raw_indexes_for_collection(&self, collection: &str) -> Arc<[IndexMeta]> {
        self.state.revisions().raw_indexes(collection, || {
            let mut out = self
                .state
                .objects()
                .indexes
                .read()
                .values()
                .filter(|index| {
                    #[cfg(test)]
                    super::derived_memo_tests::record_index_visit();
                    name_matches(&index.collection, collection)
                })
                .cloned()
                .collect::<Vec<_>>();
            out.sort_by_key(|index| index.name.to_ascii_lowercase());
            out
        })
    }

    #[must_use]
    pub fn all_indexes_snapshot(&self) -> Vec<IndexMeta> {
        let mut out = self
            .state
            .objects()
            .indexes
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        sort_indexes(&mut out);
        out.dedup();
        out
    }
}

fn sort_indexes(indexes: &mut [IndexMeta]) {
    indexes.sort_by(|left, right| {
        left.collection
            .to_ascii_lowercase()
            .cmp(&right.collection.to_ascii_lowercase())
            .then_with(|| {
                left.name
                    .to_ascii_lowercase()
                    .cmp(&right.name.to_ascii_lowercase())
            })
    });
}
