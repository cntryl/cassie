//! Decode the catalog records stored in the detached target.

use serde::de::DeserializeOwned;

use crate::adapter::database_catalog_rewrite::{key_components, key_family};
use crate::adapter::{
    key_encoding, AdapterTransaction, CassieError, MaintenanceDebt, Midge,
    NativePublicationControlScope, Query, VectorIndexRecord,
};
use crate::catalog::{
    canonical_relation_name, relation_database_name, schema_database_name,
    CollectionCardinalityStats, CollectionMeta, CompositeTypeMeta, DatabaseMeta, ExtensionMeta,
    FieldConstraint, FunctionMeta, IndexMeta, NamespaceMeta, ObjectCommentMeta, ProcedureMeta,
    ProjectionMeta, RetentionPolicyMeta, RollupMeta, SequenceMeta, ViewMeta,
};
use cassie_core::types::Schema;
use cassie_sql::definition_guard;

#[doc(hidden)]
pub struct RestoredCollection {
    pub metadata: CollectionMeta,
    pub schema: Schema,
    pub constraints: Vec<FieldConstraint>,
    pub cardinality: Option<CollectionCardinalityStats>,
}

#[doc(hidden)]
pub struct RestoredDatabaseCatalog {
    pub(super) owner: DatabaseMeta,
    pub(super) imported_frontier: u64,
    pub(super) graph_namespace_to_stage: Option<String>,
    pub namespaces: Vec<NamespaceMeta>,
    pub collections: Vec<RestoredCollection>,
    pub projections: Vec<ProjectionMeta>,
    pub indexes: Vec<IndexMeta>,
    pub vector_indexes: Vec<VectorIndexRecord>,
    pub sequences: Vec<SequenceMeta>,
    pub views: Vec<ViewMeta>,
    pub functions: Vec<FunctionMeta>,
    pub procedures: Vec<ProcedureMeta>,
    pub extensions: Vec<ExtensionMeta>,
    pub composite_types: Vec<CompositeTypeMeta>,
    pub rollups: Vec<RollupMeta>,
    pub retention_policies: Vec<RetentionPolicyMeta>,
    pub comments: Vec<ObjectCommentMeta>,
    pub debts: Vec<MaintenanceDebt>,
}

impl Midge {
    pub(super) fn load_restored_catalog(
        tx: &AdapterTransaction,
        owner: &DatabaseMeta,
    ) -> Result<RestoredDatabaseCatalog, CassieError> {
        let database = &owner.name;
        let mut catalog = RestoredDatabaseCatalog {
            owner: owner.clone(),
            imported_frontier: 0,
            graph_namespace_to_stage: None,
            namespaces: Self::load_restored_namespaces(tx, database)?,
            collections: Self::load_restored_collections(tx, database)?,
            projections: relation_records(
                tx,
                database,
                key_encoding::projection_prefix(),
                |record: &ProjectionMeta| &record.collection,
            )?,
            indexes: relation_records(
                tx,
                database,
                key_encoding::index_prefix(),
                |record: &IndexMeta| &record.collection,
            )?,
            vector_indexes: relation_records(
                tx,
                database,
                key_encoding::vector_index_prefix(),
                |record: &VectorIndexRecord| &record.collection,
            )?,
            sequences: relation_records(
                tx,
                database,
                key_encoding::sequence_prefix(),
                |record: &SequenceMeta| &record.name,
            )?,
            views: relation_records(
                tx,
                database,
                key_encoding::view_prefix(),
                |record: &ViewMeta| &record.name,
            )?,
            functions: relation_records(
                tx,
                database,
                key_encoding::function_prefix(),
                |record: &FunctionMeta| &record.name,
            )?,
            procedures: relation_records(
                tx,
                database,
                key_encoding::procedure_prefix(),
                |record: &ProcedureMeta| &record.name,
            )?,
            extensions: restored_extensions(tx, database)?,
            composite_types: Vec::new(),
            rollups: relation_records(
                tx,
                database,
                key_encoding::rollup_prefix(),
                |record: &RollupMeta| &record.name,
            )?,
            retention_policies: relation_records(
                tx,
                database,
                key_encoding::retention_prefix(),
                |record: &RetentionPolicyMeta| &record.name,
            )?,
            comments: restored_comments(tx, database)?,
            debts: relation_records(
                tx,
                database,
                key_encoding::maintenance_debt_prefix(),
                |record: &MaintenanceDebt| &record.collection,
            )?,
        };
        catalog.validate_definitions()?;
        catalog.validate_target_references(database)?;
        catalog.indexes.sort_unstable_by(|left, right| {
            left.catalog_oid()
                .is_none()
                .cmp(&right.catalog_oid().is_none())
                .then_with(|| left.collection.cmp(&right.collection))
                .then_with(|| left.name.cmp(&right.name))
        });
        for record in &mut catalog.vector_indexes {
            Self::hydrate_restored_vector_index(tx, record)?;
        }
        Ok(catalog)
    }

    fn load_restored_namespaces(
        tx: &AdapterTransaction,
        database: &str,
    ) -> Result<Vec<NamespaceMeta>, CassieError> {
        let mut namespaces = read_records(tx, key_encoding::namespace_prefix(), |key, raw| {
            let metadata: NamespaceMeta = decode_record(key, raw)?;
            require_owner(
                &metadata.name,
                schema_database_name(&metadata.name),
                database,
            )?;
            Ok(metadata)
        })?;
        for name in Self::load_namespaces(tx)? {
            require_owner(&name, schema_database_name(&name), database)?;
            if !namespaces.iter().any(|metadata| metadata.name == name) {
                namespaces.push(NamespaceMeta::new(name, None));
            }
        }
        Ok(namespaces)
    }

    fn load_restored_collections(
        tx: &AdapterTransaction,
        database: &str,
    ) -> Result<Vec<RestoredCollection>, CassieError> {
        let mut names = Self::load_collections(tx)?;
        if names.is_empty() {
            names = read_records(tx, key_encoding::schema_collection_prefix(), |key, _| {
                collection_name_from_key(key)
            })?;
        }
        let mut collections = Vec::new();
        for name in names {
            require_owner(&name, relation_database_name(&name), database)?;
            if let Some(collection) = Self::load_restored_collection(tx, &name)? {
                collections.push(collection);
            }
        }
        Ok(collections)
    }

    fn load_restored_collection(
        tx: &AdapterTransaction,
        name: &str,
    ) -> Result<Option<RestoredCollection>, CassieError> {
        let row_schema = Self::load_row_schema_from_tx(tx, name)?;
        let schema = if let Some(row_schema) = &row_schema {
            row_schema.active_schema()
        } else {
            let key = Self::collection_schema_key(name);
            let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
                return Ok(None);
            };
            decode_record(&key, &raw)?
        };
        let mut metadata = Self::load_collection_metadata_from_tx(tx, name)?
            .unwrap_or_else(|| CollectionMeta::new(name, None));
        if !metadata.has_supported_storage_version() {
            return Err(CassieError::Unsupported(format!(
                "table '{name}' has unsupported storage version {}",
                metadata.storage_version
            )));
        }
        let key = Self::constraints_key(name);
        let mut constraints = tx
            .get(&key)
            .map_err(CassieError::from)?
            .map(|raw| decode_record::<Vec<FieldConstraint>>(&key, &raw))
            .transpose()?
            .unwrap_or_default();
        for constraint in &constraints {
            definition_guard::version(constraint.definition_semantics_version)?;
        }
        if let Some(row_schema) = &row_schema {
            constraints.retain(|constraint| !row_schema.is_dropped_column(&constraint.field));
        }
        if let Some(projection) = Self::load_projection_metadata_from_tx(tx, name)? {
            metadata.row_type_revision = u64::from(projection.schema_version);
        }
        let generation = Self::load_collection_generation_from_tx(tx, name)?;
        let cardinality = Self::load_cardinality_stats_from_tx(tx, name)?
            .filter(|stats| stats.hydrated && stats.built_generation == generation);
        Ok(Some(RestoredCollection {
            metadata,
            schema,
            constraints,
            cardinality,
        }))
    }
}

impl RestoredDatabaseCatalog {
    fn validate_target_references(&self, database: &str) -> Result<(), CassieError> {
        for rollup in &self.rollups {
            require_relation_owner(&rollup.source_collection, database)?;
            require_relation_owner(&rollup.output_collection, database)?;
        }
        for policy in &self.retention_policies {
            require_relation_owner(&policy.collection, database)?;
        }
        for view in &self.views {
            if !view.function_dependency_database.is_empty()
                && !view
                    .function_dependency_database
                    .eq_ignore_ascii_case(database)
            {
                return Err(CassieError::Parse(format!(
                    "restored view '{}' refers to another database context",
                    view.name
                )));
            }
        }
        for projection in &self.projections {
            if let Some(definition) = &projection.materialized {
                let relations = definition
                    .source_collections
                    .iter()
                    .chain(std::iter::once(&definition.output_collection))
                    .chain(
                        projection
                            .versions
                            .iter()
                            .map(|version| &version.output_collection),
                    );
                for relation in relations {
                    // Embedded definitions can retain short names; their
                    // owning database still comes from the projection record.
                    if let Some(owner) = relation_database_name(relation) {
                        require_owner(relation, Some(owner), database)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_definitions(&self) -> Result<(), CassieError> {
        for projection in &self.projections {
            if let Some(definition) = &projection.materialized {
                definition_guard::text_version(definition.definition_semantics_version)?;
            }
        }
        for index in &self.indexes {
            definition_guard::index(
                index.definition_semantics_version,
                &index.expressions,
                index.predicate.as_deref(),
            )?;
        }
        for view in &self.views {
            definition_guard::text_version(view.definition_semantics_version)?;
        }
        for rollup in &self.rollups {
            definition_guard::version(rollup.definition_semantics_version)?;
        }
        Ok(())
    }
}

fn collection_name_from_key(key: &[u8]) -> Result<String, CassieError> {
    let parse_error = || CassieError::Parse("invalid relation key in database image".to_owned());
    let mut components = key_components(key).skip(3);
    let (Some(database), Some(schema), Some(relation), None) = (
        components.next(),
        components.next(),
        components.next(),
        components.next(),
    ) else {
        return Err(parse_error());
    };
    Ok(canonical_relation_name(
        std::str::from_utf8(database).map_err(|_| parse_error())?,
        std::str::from_utf8(schema).map_err(|_| parse_error())?,
        std::str::from_utf8(relation).map_err(|_| parse_error())?,
    ))
}

fn require_owner(name: &str, owner: Option<String>, database: &str) -> Result<(), CassieError> {
    if owner.is_some_and(|owner| owner.eq_ignore_ascii_case(database)) {
        return Ok(());
    }
    Err(CassieError::Parse(format!(
        "database image record '{name}' does not belong to restore target '{database}'"
    )))
}

fn require_relation_owner(name: &str, database: &str) -> Result<(), CassieError> {
    require_owner(name, relation_database_name(name), database)
}

fn relation_records<T: DeserializeOwned>(
    tx: &AdapterTransaction,
    database: &str,
    prefix: Vec<u8>,
    name: impl Fn(&T) -> &str,
) -> Result<Vec<T>, CassieError> {
    read_records(tx, prefix, |key, raw| {
        let record = decode_record(key, raw)?;
        let relation = name(&record);
        require_relation_owner(relation, database)?;
        Ok(record)
    })
}

fn restored_extensions(
    tx: &AdapterTransaction,
    database: &str,
) -> Result<Vec<ExtensionMeta>, CassieError> {
    read_records(tx, key_encoding::extension_prefix(), |key, raw| {
        let record = Midge::decode_extension_metadata(raw)?;
        require_owner(
            &record.schema,
            schema_database_name(&record.schema),
            database,
        )?;
        if !record.database.eq_ignore_ascii_case(database)
            || key != key_encoding::extension_key(&record.name)
        {
            return Err(CassieError::Parse(
                "restored extension has a mismatched owner or key".to_owned(),
            ));
        }
        Ok(record)
    })
}

fn restored_comments(
    tx: &AdapterTransaction,
    database: &str,
) -> Result<Vec<ObjectCommentMeta>, CassieError> {
    read_records(tx, key_encoding::object_comment_prefix(), |key, raw| {
        let comment: ObjectCommentMeta = decode_record(key, raw)?;
        comment.validate(database).map_err(|error| {
            CassieError::Parse(format!("invalid restored object comment: {error}"))
        })?;
        let address = &comment.address;
        if key
            != key_encoding::object_comment_key(
                address.class_oid,
                address.object_oid,
                address.object_sub_id,
            )
        {
            return Err(CassieError::Parse(
                "restored object comment key does not match its address".to_owned(),
            ));
        }
        Ok(comment)
    })
}

pub(super) fn decode_record<T: DeserializeOwned>(key: &[u8], raw: &[u8]) -> Result<T, CassieError> {
    serde_json::from_slice(raw).map_err(|error| {
        let family = key_family(key).unwrap_or("catalog");
        CassieError::Parse(format!("invalid restored {family} metadata: {error}"))
    })
}

pub(super) fn read_records<T>(
    tx: &AdapterTransaction,
    prefix: Vec<u8>,
    mut decode: impl FnMut(&[u8], &[u8]) -> Result<T, CassieError>,
) -> Result<Vec<T>, CassieError> {
    let mut records = Vec::new();
    let entries = tx
        .scan(&Query::new().prefix(prefix.into()))
        .map_err(CassieError::from)?;
    for entry in entries {
        NativePublicationControlScope::check_current()?;
        let (key, raw) = entry.map_err(CassieError::from)?;
        records.push(decode(&key, &raw)?);
    }
    Ok(records)
}
