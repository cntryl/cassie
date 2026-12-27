use std::sync::Arc;

use crate::catalog::{
    local_name, name_matches, parse_name, CollectionMeta, CollectionStorageMode, FieldConstraint,
    IndexKind, IndexMeta, ProjectionMeta,
};
use crate::state::CatalogState;
use crate::CollectionSchema;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_core::types::DataType;
use cassie_runtime::CassieError;
use cassie_vector::types::VectorIndexRecord;

#[path = "metadata/cardinality.rs"]
mod cardinality;
#[path = "metadata/controlled_schema.rs"]
mod controlled_schema;
#[doc(hidden)]
#[path = "metadata/snapshot/mod.rs"]
mod snapshot;
use controlled_schema::view_schema_to_collection_schema;
pub use controlled_schema::AnalyticalOutputSchema;
pub use snapshot::ControlledCatalogSnapshot;
#[path = "metadata/explain_metadata.rs"]
mod explain_metadata;
#[path = "metadata/function_inputs.rs"]
mod function_inputs;
#[doc(hidden)]
pub use function_inputs::FunctionInputScope;

#[derive(Debug, Clone)]
pub struct Catalog {
    pub(super) state: CatalogState<crate::subquery_outcome::SubqueryOutcome>,
}

thread_local! {
    // A synchronous statement can inspect more than one catalog (its private
    // view and the published one). Count actual list access on that worker.
    static CONSTRAINT_LIST_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[doc(hidden)]
#[must_use]
pub fn constraint_list_reads() -> usize {
    CONSTRAINT_LIST_READS.with(std::cell::Cell::get)
}

pub(super) fn record_constraint_list_read() {
    CONSTRAINT_LIST_READS.with(|count| count.set(count.get().saturating_add(1)));
}

#[cfg(test)]
thread_local! {
    static DERIVED_METADATA_DERIVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn derived_metadata_derivations() -> usize {
    DERIVED_METADATA_DERIVATIONS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_derived_metadata_derivation() {
    DERIVED_METADATA_DERIVATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(test))]
const fn record_derived_metadata_derivation() {}

#[cfg(test)]
#[path = "metadata/derived_memo_tests.rs"]
mod derived_memo_tests;

#[path = "metadata/index_namespace.rs"]
mod index_namespace;
#[path = "metadata/index_relations.rs"]
mod index_relations;
#[path = "metadata_comments.rs"]
mod metadata_comments;
#[path = "metadata_databases.rs"]
mod metadata_databases;
#[path = "metadata_domains.rs"]
mod metadata_domains;
#[path = "metadata_stored_names.rs"]
mod metadata_stored_names;
#[path = "metadata_text_fields.rs"]
mod metadata_text_fields;

impl Catalog {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: CatalogState::new(),
        }
    }

    /// The versioned catalog state this catalog publishes and reads.
    #[doc(hidden)]
    #[must_use]
    pub fn state(&self) -> &CatalogState<crate::subquery_outcome::SubqueryOutcome> {
        &self.state
    }

    #[must_use]
    pub fn version(&self) -> u64 {
        self.state.version()
    }

    /// Whether `other` is this catalog's own live state, so replacing one with
    /// a clone of the other changes nothing.
    #[must_use]
    pub fn shares_state_with(&self, other: &Self) -> bool {
        self.state.shares_state_with(&other.state)
    }

    #[must_use]
    pub fn binding_revision(&self) -> u64 {
        self.state.binding_revision()
    }

    /// `derive`'s query indexes for `collection`, derived once per binding
    /// revision of this catalog.
    pub fn memoized_query_indexes(
        &self,
        collection: &str,
        derive: impl FnOnce() -> Vec<IndexMeta>,
    ) -> Arc<[IndexMeta]> {
        self.state.revisions().query_indexes(collection, || {
            record_derived_metadata_derivation();
            derive()
        })
    }

    /// Publishes a private transaction snapshot while the caller holds the
    /// catalog publication write guard.
    pub fn publish_transaction_snapshot(&self, snapshot: &Self) {
        (*self.state.collections().write()).clone_from(&snapshot.state.collections().read());
        (*self.state.namespaces().write()).clone_from(&snapshot.state.namespaces().read());
        (*self.state.schemas().write()).clone_from(&snapshot.state.schemas().read());
        (*self.state.objects().constraints.write())
            .clone_from(&snapshot.state.objects().constraints.read());
        (*self.state.objects().indexes.write())
            .clone_from(&snapshot.state.objects().indexes.read());
        (*self.state.objects().property_graphs.write())
            .clone_from(&snapshot.state.objects().property_graphs.read());
        (*self.state.objects().views.write()).clone_from(&snapshot.state.objects().views.read());
        (*self.state.objects().extensions.write())
            .clone_from(&snapshot.state.objects().extensions.read());
        (*self.state.objects().composite_types.write())
            .clone_from(&snapshot.state.objects().composite_types.read());
        (*self.state.objects().domain_types.write())
            .clone_from(&snapshot.state.objects().domain_types.read());
        (*self.state.objects().enum_types.write())
            .clone_from(&snapshot.state.objects().enum_types.read());
        self.clear_uncommitted_enum_labels();
        (*self.state.objects().sequences.write())
            .clone_from(&snapshot.state.objects().sequences.read());
        (*self.state.objects().rollups.write())
            .clone_from(&snapshot.state.objects().rollups.read());
        (*self.state.objects().retention_policies.write())
            .clone_from(&snapshot.state.objects().retention_policies.read());
        (*self.state.objects().vector_indexes.write())
            .clone_from(&snapshot.state.objects().vector_indexes.read());
        (*self.state.projections().write()).clone_from(&snapshot.state.projections().read());
        (*self.state.objects().cardinality.write())
            .clone_from(&snapshot.state.objects().cardinality.read());
        (*self.state.objects().object_comments.write())
            .clone_from(&snapshot.state.objects().object_comments.read());
        (*self.state.objects().role_object_grants.write())
            .clone_from(&snapshot.state.objects().role_object_grants.read());
        self.bump_version();
    }

    pub fn register_collection(&self, name: &str, schema: Vec<(String, DataType)>) {
        self.register_collection_with_constraints(name, schema, Vec::new());
    }

    pub fn register_collection_with_constraints(
        &self,
        name: &str,
        schema: Vec<(String, DataType)>,
        constraints: Vec<FieldConstraint>,
    ) {
        self.register_collection_meta_with_constraints(
            CollectionMeta::new(name, None),
            schema,
            constraints,
        );
    }

    pub fn register_collection_meta_with_constraints(
        &self,
        metadata: CollectionMeta,
        schema: Vec<(String, DataType)>,
        constraints: Vec<FieldConstraint>,
    ) {
        let mut collections = self.state.collections().write();
        let name = metadata.name.clone();
        collections.insert(name.clone(), metadata);

        let mut schemas = self.state.schemas().write();
        let fields = schema
            .into_iter()
            .map(|(name, data_type)| crate::FieldMeta::declared(name, data_type, true, Some(1.0)))
            .collect();
        schemas.insert(
            name.clone(),
            CollectionSchema {
                collection: name.clone(),
                fields,
            },
        );

        let normalized = constraints
            .into_iter()
            .filter(Self::is_constraint_populated)
            .collect::<Vec<_>>();
        self.state
            .objects()
            .constraints
            .write()
            .insert(name.clone(), normalized);
        self.register_projection_metadata(ProjectionMeta::new(&name, 1));
        self.state.objects().cardinality.write().insert(
            name.clone(),
            CollectionCardinalityStats {
                hydrated: false,
                ..CollectionCardinalityStats::default()
            },
        );
        self.bump_version();
    }

    #[must_use]
    pub fn get_collection(&self, name: &str) -> Option<CollectionMeta> {
        let collections = self.state.collections().read();
        collections.get(name).cloned().or_else(|| {
            collections
                .iter()
                .find(|(stored, _)| name_matches(stored, name))
                .map(|(_, metadata)| metadata.clone())
        })
    }

    #[must_use]
    pub fn collection_storage_id(&self, name: &str) -> Option<u64> {
        let collections = self.state.collections().read();
        collections
            .get(name)
            .or_else(|| {
                collections
                    .iter()
                    .find(|(stored, _)| name_matches(stored, name))
                    .map(|(_, metadata)| metadata)
            })
            .map(|metadata| metadata.storage_id)
    }

    #[must_use]
    pub fn contains_collection_storage_id(&self, storage_id: u64) -> bool {
        self.state
            .collections()
            .read()
            .values()
            .any(|metadata| metadata.storage_id == storage_id)
    }

    /// Records the authoritative storage mode after a committed conversion.
    pub fn set_collection_storage_mode(&self, name: &str, mode: CollectionStorageMode) {
        let mut collections = self.state.collections().write();
        let key = if collections.contains_key(name) {
            Some(name.to_string())
        } else {
            collections
                .keys()
                .find(|stored| name_matches(stored, name))
                .cloned()
        };
        if let Some(metadata) = key.and_then(|key| collections.get_mut(&key)) {
            metadata.storage_mode = mode;
            drop(collections);
            self.bump_version();
        }
    }

    #[must_use]
    pub fn collection_storage_mode(&self, name: &str) -> Option<CollectionStorageMode> {
        let base = self.get_collection(name)?.storage_mode;
        if matches!(
            base,
            CollectionStorageMode::ColumnStore | CollectionStorageMode::ColumnIndexed
        ) {
            return Some(base);
        }
        let has_column_index = self
            .state
            .objects()
            .indexes
            .read()
            .values()
            .any(|index| index.collection == name && index.kind == IndexKind::Column);
        Some(if has_column_index {
            CollectionStorageMode::ColumnIndexed
        } else {
            CollectionStorageMode::RowStore
        })
    }

    #[must_use]
    pub fn list_collections(&self) -> Vec<CollectionMeta> {
        let mut out = self.list_collections_canonical();
        for collection in &mut out {
            collection.name = local_name(&collection.name);
        }
        out
    }

    /// Cached registration count for storage-independent health probes.
    #[must_use]
    pub fn registered_collection_count(&self) -> usize {
        self.state.collections().read().len()
    }

    #[must_use]
    pub fn list_collections_canonical(&self) -> Vec<CollectionMeta> {
        let collections = self.state.collections().read();
        let mut out = collections.values().cloned().collect::<Vec<_>>();
        out.sort_by_key(|entry| entry.name.to_ascii_lowercase());
        out
    }

    /// The name of the table that has the storage identity `id`.
    #[must_use]
    pub fn collection_name_by_storage_id(&self, id: u64) -> Option<String> {
        let collections = self.state.collections().read();
        // Like the stable listing sort, keep the first map entry when keys tie.
        collections
            .values()
            .filter(|collection| collection.storage_id == id)
            .min_by(|left, right| {
                left.name
                    .bytes()
                    .map(|byte| byte.to_ascii_lowercase())
                    .cmp(right.name.bytes().map(|byte| byte.to_ascii_lowercase()))
            })
            .map(|collection| collection.name.clone())
    }

    #[must_use]
    pub fn namespace_exists(&self, namespace: &str) -> bool {
        let namespaces = self.state.namespaces().read();
        namespaces.contains_key(namespace)
            // The schema of a session's temporary tables has no record of its own.
            || namespace
                .rsplit('.')
                .next()
                .is_some_and(cassie_core::catalog::scope::is_temporary_schema)
            || namespaces
                .keys()
                .any(|stored| name_matches(stored, namespace))
    }

    pub fn clear(&self) {
        self.state.database_map().write().clear();
        self.state.collections().write().clear();
        self.state.namespaces().write().clear();
        self.state.schemas().write().clear();
        self.state.projections().write().clear();
        self.state.objects().constraints.write().clear();
        self.state.objects().functions.write().clear();
        self.state.objects().procedures.write().clear();
        self.state.objects().extensions.write().clear();
        self.state.objects().composite_types.write().clear();
        self.state.objects().domain_types.write().clear();
        self.state.objects().enum_types.write().clear();
        self.state.objects().views.write().clear();
        self.state.objects().roles.write().clear();
        self.state.objects().sequences.write().clear();
        self.state.objects().rollups.write().clear();
        self.state.objects().retention_policies.write().clear();
        self.state.objects().indexes.write().clear();
        self.state.objects().property_graphs.write().clear();
        self.state.objects().vector_indexes.write().clear();
        self.state.objects().cardinality.write().clear();
        self.state
            .objects()
            .projection_comparison_reports
            .write()
            .clear();
        self.state
            .objects()
            .projection_consistency_reports
            .write()
            .clear();
        self.state
            .objects()
            .projection_repair_reports
            .write()
            .clear();
        self.state.objects().operational_assignments.write().clear();
        self.state.objects().maintenance_debts.write().clear();
        self.state.objects().object_comments.write().clear();
        self.state.objects().role_object_grants.write().clear();
        self.bump_version();
    }

    /// Removes a collection and every catalog entry keyed by it.
    ///
    /// # Errors
    ///
    /// Returns `CollectionNotFound` when no collection is stored under exactly
    /// `collection`; dependent entries under that key are still cleared.
    pub fn unregister_collection(&self, collection: &str) -> Result<(), CassieError> {
        let removed = self
            .state
            .collections()
            .write()
            .remove(collection)
            .is_some();
        self.state.schemas().write().remove(collection);
        self.state.projections().write().remove(collection);
        self.state.objects().constraints.write().remove(collection);
        self.state
            .objects()
            .indexes
            .write()
            .retain(|_, index| index.collection != collection);
        self.state
            .objects()
            .vector_indexes
            .write()
            .retain(|_, record| record.collection != collection);
        self.state.objects().cardinality.write().remove(collection);
        self.state
            .objects()
            .rollups
            .write()
            .retain(|_, rollup| rollup.source_collection != collection);
        self.state
            .objects()
            .retention_policies
            .write()
            .retain(|_, policy| policy.collection != collection);
        self.state
            .objects()
            .projection_comparison_reports
            .write()
            .retain(|_, report| report.target != collection);
        self.state
            .objects()
            .projection_consistency_reports
            .write()
            .retain(|_, report| report.projection_id != collection);
        self.state
            .objects()
            .projection_repair_reports
            .write()
            .retain(|_, report| report.projection_name != collection);
        self.bump_version();
        if removed {
            Ok(())
        } else {
            Err(CassieError::CollectionNotFound(collection.to_string()))
        }
    }

    #[must_use]
    pub fn get_constraints(&self, collection: &str) -> Vec<FieldConstraint> {
        record_constraint_list_read();
        let constraints = self.state.objects().constraints.read();
        constraints
            .get(collection)
            .cloned()
            .or_else(|| {
                constraints
                    .iter()
                    .find(|(stored, _)| name_matches(stored, collection))
                    .map(|(_, value)| value.clone())
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn get_constraint(&self, collection: &str, field: &str) -> Option<FieldConstraint> {
        self.state
            .objects()
            .constraints
            .read()
            .get(collection)
            .and_then(|constraints| {
                constraints
                    .iter()
                    .find(|constraint| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::reference_matches_stored(
                            field,
                            &constraint.field,
                        )
                    })
                    .cloned()
            })
    }

    /// Returns lowercase names of columns that cannot store NULL values.
    #[must_use]
    /// The stored keys of `collection`'s NOT NULL and primary-key fields.
    pub fn not_null_fields(&self, collection: &str) -> Arc<std::collections::BTreeSet<String>> {
        self.state.revisions().not_null_fields(collection, || {
            record_derived_metadata_derivation();
            self.get_constraints(collection)
                .into_iter()
                .filter(|constraint| constraint.not_null || constraint.primary_key)
                .map(|constraint| {
                    cassie_sql::column_identifier::ColumnIdentifierPath::stored_field_key(
                        &constraint.field,
                    )
                })
                .collect()
        })
    }

    pub fn register_constraints(&self, collection: &str, constraints: Vec<FieldConstraint>) {
        let normalized = constraints
            .into_iter()
            .filter(Self::is_constraint_populated)
            .collect::<Vec<_>>();
        self.state
            .objects()
            .constraints
            .write()
            .insert(collection.to_string(), normalized);
        self.bump_version();
    }

    pub fn replace_collection_constraint_set(
        &self,
        collection: &str,
        constraints: Vec<FieldConstraint>,
    ) {
        self.register_constraints(collection, constraints);
    }

    pub fn replace_constraints_for_field(
        &self,
        collection: &str,
        field: &str,
        constraint: Option<FieldConstraint>,
    ) {
        let mut constraints = self.state.objects().constraints.write();
        let Some(entries) = constraints.get_mut(collection) else {
            return;
        };

        let position = entries.iter().position(|entry| entry.field == field);
        match (position, constraint) {
            (Some(position), Some(constraint)) => {
                entries[position] = constraint;
            }
            (Some(position), None) => {
                entries.remove(position);
            }
            (None, Some(constraint)) => entries.push(constraint),
            (None, None) => {}
        }
        self.bump_version();
    }

    #[must_use]
    pub fn get_schema(&self, collection: &str) -> Option<CollectionSchema> {
        if let Some(schema) = self.inspect_analytical_output_schema(collection, Clone::clone) {
            return Some(schema);
        }
        let schemas = self.state.schemas().read();
        if let Some(schema) = schemas.get(collection).cloned() {
            return Some(schema);
        }
        if let Some(schema) = schemas
            .iter()
            .find(|(stored, _)| name_matches(stored, collection))
            .map(|(_, schema)| schema.clone())
        {
            return Some(schema);
        }
        drop(schemas);

        let views = self.state.objects().views.read();
        views
            .get(collection)
            .or_else(|| {
                views
                    .iter()
                    .find(|(stored, _)| name_matches(stored, collection))
                    .map(|(_, view)| view)
            })
            .map(|view| view_schema_to_collection_schema(&view.name, &view.schema))
            .or_else(|| {
                let projection = self.get_materialized_projection(collection)?;
                let materialized = projection.materialized?;
                crate::catalog::is_sql_materialized_view(&materialized).then(|| {
                    view_schema_to_collection_schema(
                        &projection.collection,
                        &materialized.output_schema,
                    )
                })
            })
    }

    #[must_use]
    pub fn field_type(&self, collection: &str, field: &str) -> Option<DataType> {
        let reference = cassie_sql::column_identifier::ColumnIdentifierPath::parse(field).ok()?;
        let type_in = |schema: &CollectionSchema| {
            schema
                .fields
                .iter()
                .find(|entry| reference.matches_field_name(&entry.name))
                .map(|entry| entry.data_type.clone())
        };
        self.inspect_collection_schema(collection, type_in)
            .unwrap_or_else(|| self.get_schema(collection).as_ref().and_then(type_in))
    }

    pub fn add_collection_field(&self, collection: &str, name: String, data_type: DataType) {
        let mut schemas = self.state.schemas().write();
        let Some(schema) = schemas.get_mut(collection) else {
            return;
        };

        if schema.fields.iter().any(|field| field.name == name) {
            return;
        }

        schema
            .fields
            .push(crate::FieldMeta::declared(name, data_type, true, Some(1.0)));
        self.bump_version();
    }

    pub fn set_collection_field_type(&self, collection: &str, name: &str, data_type: DataType) {
        let mut schemas = self.state.schemas().write();
        if let Some(field) = schemas
            .get_mut(collection)
            .and_then(|schema| schema.fields.iter_mut().find(|field| field.name == name))
        {
            field.data_type = match data_type {
                DataType::Domain(domain) => {
                    let base = domain.base.clone();
                    field.domain = Some(domain);
                    base
                }
                data_type => data_type,
            };
            self.bump_version();
        }
    }

    pub fn remove_collection_field(&self, collection: &str, name: &str) {
        let mut schemas = self.state.schemas().write();
        let Some(schema) = schemas.get_mut(collection) else {
            return;
        };

        schema.fields.retain(|field| field.name != name);
        self.state.objects().indexes.write().retain(|_, index| {
            index.collection != collection
                || index.kind != IndexKind::Column
                || !index.normalized_fields().iter().any(|field| {
                    cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                        field, name,
                    )
                })
        });
        self.state
            .objects()
            .retention_policies
            .write()
            .retain(|_, policy| {
                policy.collection != collection
                    || !cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                        &policy.timestamp_field,
                        name,
                    )
            });
        self.bump_version();
    }

    /// Moves a collection and every catalog entry keyed by it to `next_name`.
    ///
    /// # Errors
    ///
    /// Returns `CollectionNotFound` without changing the catalog when no
    /// collection is stored under exactly `current_name`.
    pub fn rename_collection(
        &self,
        current_name: &str,
        next_name: &str,
    ) -> Result<(), CassieError> {
        let mut collections = self.state.collections().write();
        let Some(mut metadata) = collections.remove(current_name) else {
            return Err(CassieError::CollectionNotFound(current_name.to_string()));
        };
        metadata.name = next_name.to_string();
        collections.insert(next_name.to_string(), metadata);

        let mut schemas = self.state.schemas().write();
        if let Some(schema) = schemas.remove(current_name) {
            schemas.insert(
                next_name.to_string(),
                CollectionSchema {
                    collection: next_name.to_string(),
                    fields: schema.fields,
                },
            );
        }
        let mut projections = self.state.projections().write();
        if let Some(mut projection) = projections.remove(current_name) {
            projection.collection = next_name.to_string();
            if projection.projection_id == current_name {
                projection.projection_id = next_name.to_string();
            }
            projections.insert(next_name.to_string(), projection);
        }

        let normalized_constraints = {
            let mut constraints = self.state.objects().constraints.write();
            constraints.remove(current_name).unwrap_or_default()
        };
        if !normalized_constraints.is_empty() {
            self.state
                .objects()
                .constraints
                .write()
                .insert(next_name.to_string(), normalized_constraints);
        }

        let mut indexes = self.state.objects().indexes.write();
        let existing_indexes = indexes
            .iter()
            .filter(|(_, index)| index.collection == current_name)
            .map(|(key, index)| (key.clone(), index.clone()))
            .collect::<Vec<_>>();

        for (key, mut index) in existing_indexes {
            indexes.remove(&key);
            let next_index_name =
                index_relations::rename_scoped_index_name(current_name, next_name, &index.name);
            if next_index_name != index.name {
                index.preserve_identity_before_name_change();
                index.name = next_index_name;
            }
            index.collection = next_name.to_string();
            indexes.insert(Self::index_key(&index.collection, &index.name), index);
        }

        let mut vector_indexes = self.state.objects().vector_indexes.write();
        let keys: Vec<(String, String)> = vector_indexes
            .iter()
            .filter(|(_, record)| record.collection == current_name)
            .map(|(key, record)| (key.clone(), record.field.clone()))
            .collect::<Vec<_>>();

        for (key, field) in keys {
            if let Some(mut metadata) = vector_indexes.remove(&key) {
                metadata.collection = next_name.to_string();
                let next_key = Self::vector_index_key(&metadata.collection, &field);
                vector_indexes.insert(next_key, metadata);
            }
        }

        let mut cardinality = self.state.objects().cardinality.write();
        if let Some(stats) = cardinality.remove(current_name) {
            cardinality.insert(next_name.to_string(), stats);
        }

        let mut rollups = self.state.objects().rollups.write();
        for rollup in rollups.values_mut() {
            if rollup.source_collection == current_name {
                rollup.source_collection = next_name.to_string();
            }
        }
        let mut retention_policies = self.state.objects().retention_policies.write();
        for policy in retention_policies.values_mut() {
            if policy.collection == current_name {
                policy.collection = next_name.to_string();
            }
        }
        self.bump_version();
        Ok(())
    }

    pub fn rename_collection_field(&self, collection: &str, current_name: &str, next_name: &str) {
        let mut schemas = self.state.schemas().write();
        let Some(schema) = schemas.get_mut(collection) else {
            return;
        };

        let Some(field) = schema.fields.iter_mut().find(|entry| {
            cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                &entry.name,
                current_name,
            )
        }) else {
            return;
        };
        field.name = next_name.to_string();

        let mut constraints = self.state.objects().constraints.write();
        if let Some(entries) = constraints.get_mut(collection) {
            for constraint in entries {
                constraint.rename_column(current_name, next_name);
            }
        }

        let mut indexes = self.state.objects().indexes.write();
        for index in indexes
            .values_mut()
            .filter(|index| index.collection == collection)
        {
            let _ = index.rename_field(current_name, next_name);
        }

        let mut vector_indexes = self.state.objects().vector_indexes.write();
        let keys = vector_indexes
            .iter()
            .filter(|(_, record)| record.collection == collection)
            .map(|(key, record)| {
                (
                    key.clone(),
                    record.field.clone(),
                    record.source_field.clone(),
                )
            })
            .collect::<Vec<_>>();
        for (key, field, source_field) in keys {
            let Some(mut record) = vector_indexes.remove(&key) else {
                continue;
            };
            let mut changed_key = false;
            if cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                &field,
                current_name,
            ) {
                record.field = next_name.to_string();
                changed_key = true;
            }
            if cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                &source_field,
                current_name,
            ) {
                record.source_field = next_name.to_string();
            }
            let next_key = if changed_key {
                Self::vector_index_key(collection, &record.field)
            } else {
                key
            };
            vector_indexes.insert(next_key, record);
        }

        let mut retention_policies = self.state.objects().retention_policies.write();
        for policy in retention_policies
            .values_mut()
            .filter(|policy| policy.collection == collection)
        {
            if cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                &policy.timestamp_field,
                current_name,
            ) {
                policy.timestamp_field = next_name.to_string();
            }
        }

        self.bump_version();
    }

    #[must_use]
    pub fn exists(&self, collection: &str) -> bool {
        let collections = self.state.collections().read();
        collections.contains_key(collection)
            || collections
                .keys()
                .any(|stored| name_matches(stored, collection))
    }

    #[must_use]
    pub fn relation_exists(&self, name: &str) -> bool {
        if self.exists(name) {
            return true;
        }

        if self
            .state
            .objects()
            .views
            .read()
            .keys()
            .any(|stored| name_matches(stored, name))
        {
            return true;
        }

        self.is_materialized_projection(name)
    }

    pub fn register_vector_index(&self, record: VectorIndexRecord) {
        let mut indexes = self.state.objects().vector_indexes.write();
        let key = Self::vector_index_key(&record.collection, &record.field);
        indexes.insert(key, record);
        self.bump_version();
    }

    pub fn unregister_vector_index(&self, collection: &str, field: &str) {
        let mut indexes = self.state.objects().vector_indexes.write();
        let key = Self::vector_index_key(collection, field);
        if indexes.remove(&key).is_none() {
            let matching_key = indexes
                .iter()
                .find(|(_, record)| {
                    name_matches(&record.collection, collection) && record.field == field
                })
                .map(|(stored_key, _)| stored_key.clone());
            if let Some(stored_key) = matching_key {
                indexes.remove(&stored_key);
            }
        }
        self.bump_version();
    }

    #[must_use]
    pub fn get_vector_index(
        &self,
        collection: &str,
        vector_field: &str,
    ) -> Option<VectorIndexRecord> {
        let indexes = self.state.objects().vector_indexes.read();
        let record = indexes
            .get(&Self::vector_index_key(collection, vector_field))
            .cloned()
            .or_else(|| {
                indexes
                    .values()
                    .find(|record| {
                        name_matches(&record.collection, collection)
                            && cassie_sql::column_identifier::ColumnIdentifierPath::matches_stored_field(
                                vector_field,
                                &record.field,
                            )
                    })
                    .cloned()
            })?;
        if matches!(
            parse_name(collection),
            Ok(crate::catalog::ParsedName::Unqualified(_))
        ) {
            let mut display = record;
            display.collection = local_name(&display.collection);
            Some(display)
        } else {
            Some(record)
        }
    }

    #[must_use]
    pub fn list_vector_indexes(&self, collection: &str) -> Vec<VectorIndexRecord> {
        let indexes = self.state.objects().vector_indexes.read();
        indexes
            .values()
            .filter(|record| name_matches(&record.collection, collection))
            .cloned()
            .collect()
    }

    pub fn clear_vector_indexes(&self, collection: &str) {
        let mut indexes = self.state.objects().vector_indexes.write();
        indexes.retain(|_, value| !name_matches(&value.collection, collection));
        self.bump_version();
    }

    #[must_use]
    pub fn vector_index_key(collection: &str, field: &str) -> String {
        format!("{collection}:{field}")
    }

    fn index_key(collection: &str, name: &str) -> String {
        format!("{collection}:{name}")
    }

    fn is_constraint_populated(constraint: &FieldConstraint) -> bool {
        constraint.primary_key
            || constraint.unique
            || constraint.not_null
            || constraint.default_value.is_some()
            || constraint.default_expression.is_some()
            || constraint.default_sequence.is_some()
            || constraint.check.is_some()
            || constraint.generated.is_some()
            || constraint.references_table.is_some()
            || constraint.storage.is_some()
            || constraint.compression.is_some()
    }

    // Catalog writers default to changing bindings. Only operators that
    // update planner hints or data-maintenance state may use the other bump.
    pub fn bump_version(&self) {
        self.state.bump_catalog_revision();
    }

    fn bump_maintenance_version(&self) {
        self.state.bump_maintenance_revision();
    }
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}
