use cassie::app::Cassie;
use cassie::catalog::{IndexKind, IndexMeta};
use cassie::embeddings::{
    DistanceMetric, HnswIndexOptions, VectorIndexMetadata, VectorIndexRecord, VectorIndexType,
};
use cassie::types::{DataType, FieldSchema, Schema};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};
use std::collections::BTreeMap;

use super::support_sql as support;
use support::*;

fn use_local_storage() {
    std::env::set_var("CASSIE_STORAGE_MODE", "local");
}

fn clear_normalized_sidecars(cassie: &Cassie, collection: &str, field: &str) {
    let prefix = cassie
        .midge
        .normalized_vector_prefix_for_diagnostics(collection, field)
        .unwrap();
    let entries = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .unwrap();
    let mut tx = cassie.midge.data_tx(TransactionMode::ReadWrite).unwrap();
    for (key, _) in entries {
        tx.delete(key).unwrap();
    }
    tx.commit(WriteOptions::strict()).unwrap();
}

#[test]
fn should_persist_vector_index_metadata() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        // Act
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();

        let collection = "index_meta_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "title".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "content".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "embedding".to_string(),
                    data_type: DataType::Vector(Some(3)),
                    nullable: true,
                },
            ],
        };

        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect(),
        );

        let record = VectorIndexRecord {
            collection: collection.to_string(),
            field: "embedding".to_string(),
            source_field: "content".to_string(),
            metadata: VectorIndexMetadata {
                provider: "openai".to_string(),
                model: "text-embedding-3-small".to_string(),
                dimensions: 3,
                metric: DistanceMetric::Cosine,
                index_type: VectorIndexType::BruteForce,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };

        cassie.midge.put_vector_index(record.clone()).unwrap();

        let loaded = cassie
            .midge
            .get_vector_index(collection, "embedding")
            .unwrap()
            .unwrap();

        // Assert
        assert_eq!(loaded, record);
    });
}

#[test]
fn should_persist_hnsw_vector_index_metadata() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let collection = "hnsw_index_meta_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "content".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "embedding".to_string(),
                    data_type: DataType::Vector(Some(3)),
                    nullable: true,
                },
            ],
        };
        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect(),
        );
        let record = VectorIndexRecord {
            collection: collection.to_string(),
            field: "embedding".to_string(),
            source_field: "content".to_string(),
            metadata: VectorIndexMetadata {
                provider: "manual".to_string(),
                model: "manual".to_string(),
                dimensions: 3,
                metric: DistanceMetric::L2,
                index_type: VectorIndexType::Hnsw,
                hnsw: Some(HnswIndexOptions {
                    version: 1,
                    m: 12,
                    ef_construction: 96,
                    ef_search: 48,
                }),
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };

        // Act
        cassie.midge.put_vector_index(record.clone()).unwrap();
        let loaded = cassie
            .midge
            .get_vector_index(collection, "embedding")
            .unwrap()
            .unwrap();

        // Assert
        assert_eq!(loaded.collection, record.collection);
        assert_eq!(loaded.field, record.field);
        assert_eq!(loaded.source_field, record.source_field);
        assert_eq!(loaded.metadata.index_type, VectorIndexType::Hnsw);
        assert_eq!(loaded.metadata.hnsw, record.metadata.hnsw);
        let graph = loaded.metadata.hnsw_graph.expect("hnsw graph state");
        assert_eq!(graph.row_count, 0);
        assert_ne!(graph.source_fingerprint, 0);
    });
}

#[test]
fn should_reload_registry_after_restart_simulation() {
    // Arrange
    use_local_storage();
    let path = data_dir("restart");
    let path_for_cleanup = path.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        // Act
        let cassie = Cassie::new_with_data_dir(&path).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();

        let collection = "restart_index_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "text".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "vector".to_string(),
                    data_type: DataType::Vector(Some(2)),
                    nullable: true,
                },
            ],
        };

        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect(),
        );

        let record = VectorIndexRecord {
            collection: collection.to_string(),
            field: "vector".to_string(),
            source_field: "text".to_string(),
            metadata: VectorIndexMetadata {
                provider: "voyage".to_string(),
                model: "voyage-3-large".to_string(),
                dimensions: 2,
                metric: DistanceMetric::L2,
                index_type: VectorIndexType::BruteForce,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };

        cassie.midge.put_vector_index(record.clone()).unwrap();
        let before_restart = cassie
            .midge
            .list_vector_indexes()
            .expect("vector indexes before restart");
        assert_eq!(before_restart.len(), 1);
        assert_eq!(before_restart[0], record);

        drop(cassie);
        let restarted = Cassie::new_with_data_dir(&path).unwrap();
        restarted.startup().unwrap();

        let stored = restarted
            .midge
            .list_vector_indexes()
            .expect("stored vector index records");
        assert_ne!(stored, [] as [cassie::embeddings::VectorIndexRecord; 0]);

        let hydrated = restarted
            .catalog
            .get_vector_index(collection, "vector")
            .unwrap();

        // Assert
        assert_eq!(hydrated, record);
    });

    let _ = std::fs::remove_dir_all(path_for_cleanup);
}

#[test]
fn should_rebuild_missing_normalized_sidecars_on_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("normalized_restart");
    let path_for_cleanup = path.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        // Act
        let cassie = Cassie::new_with_data_dir(&path).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();

        let collection = "normalized_restart_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "body".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "embedding".to_string(),
                    data_type: DataType::Vector(Some(3)),
                    nullable: true,
                },
            ],
        };

        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect(),
        );

        let record = VectorIndexRecord {
            collection: collection.to_string(),
            field: "embedding".to_string(),
            source_field: "body".to_string(),
            metadata: VectorIndexMetadata {
                provider: "manual".to_string(),
                model: "manual".to_string(),
                dimensions: 3,
                metric: DistanceMetric::Cosine,
                index_type: VectorIndexType::BruteForce,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };
        cassie.midge.put_vector_index(record.clone()).unwrap();

        cassie
            .midge
            .put_document(
                collection,
                Some("doc-1".to_string()),
                serde_json::json!({
                    "body": "alpha",
                    "embedding": [3.0, 4.0, 0.0],
                }),
            )
            .unwrap();

        let stored = cassie
            .midge
            .get_normalized_vector(collection, "embedding", "doc-1")
            .unwrap()
            .unwrap();
        assert_eq!(stored.values, vec![0.6, 0.8, 0.0]);

        clear_normalized_sidecars(&cassie, collection, "embedding");
        assert!(cassie
            .midge
            .get_normalized_vector(collection, "embedding", "doc-1")
            .unwrap()
            .is_none());

        drop(cassie);
        let restarted = Cassie::new_with_data_dir(&path).unwrap();
        restarted.startup().unwrap();

        let rebuilt = restarted
            .midge
            .get_normalized_vector(collection, "embedding", "doc-1")
            .unwrap()
            .unwrap();

        // Assert
        assert_eq!(rebuilt.collection, collection);
        assert_eq!(rebuilt.field, "embedding");
        assert_eq!(rebuilt.id, "doc-1");
        assert_eq!(rebuilt.dimensions, 3);
        assert_eq!(rebuilt.metric, DistanceMetric::Cosine);
        assert!(rebuilt.payload_available);
        assert_eq!(rebuilt.normalization_version, 1);
        assert_eq!(rebuilt.values, vec![0.6, 0.8, 0.0]);
        assert!((rebuilt.magnitude - 5.0).abs() < f64::EPSILON);
    });

    let _ = std::fs::remove_dir_all(path_for_cleanup);
}

#[test]
fn should_remove_vector_state_when_dropping_vector_field() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let collection = "drop_vector_field_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "title".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "embedding".to_string(),
                    data_type: DataType::Vector(Some(3)),
                    nullable: true,
                },
            ],
        };
        cassie.midge.create_collection(collection, schema).unwrap();
        let vector = VectorIndexRecord {
            collection: collection.to_string(),
            field: "embedding".to_string(),
            source_field: "title".to_string(),
            metadata: VectorIndexMetadata {
                provider: "openai".to_string(),
                model: "text-embedding-3-small".to_string(),
                dimensions: 3,
                metric: DistanceMetric::Cosine,
                index_type: VectorIndexType::Hnsw,
                hnsw: Some(HnswIndexOptions::default()),
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };
        cassie.midge.put_vector_index(vector).unwrap();
        cassie
            .midge
            .put_index(&IndexMeta {
                definition_semantics_version: 0,
                collection: collection.to_string(),
                name: "drop_vector_field_idx".to_string(),
                field: "embedding".to_string(),
                fields: vec!["embedding".to_string()],
                expressions: Vec::new(),
                include_fields: Vec::new(),
                predicate: None,
                kind: IndexKind::Vector,
                unique: false,
                options: BTreeMap::new(),
            })
            .unwrap();
        assert!(cassie
            .midge
            .get_vector_index_state(collection, "embedding")
            .unwrap()
            .is_some());

        // Act
        cassie
            .midge
            .alter_collection_drop_column(collection, "embedding")
            .unwrap();

        // Assert
        assert!(cassie
            .midge
            .get_vector_index(collection, "embedding")
            .unwrap()
            .is_none());
        assert!(cassie
            .midge
            .get_vector_index_state(collection, "embedding")
            .unwrap()
            .is_none());
        assert!(cassie
            .midge
            .get_index(collection, "drop_vector_field_idx")
            .unwrap()
            .is_none());
    });
}

#[test]
fn should_reject_normalized_sidecar_rebuild_when_index_dimensions_do_not_match_document_values() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        // Act
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();

        let collection = "normalized_dimension_mismatch_docs";
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "embedding".to_string(),
                data_type: DataType::Vector(Some(3)),
                nullable: true,
            }],
        };

        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect(),
        );

        let record = VectorIndexRecord {
            collection: collection.to_string(),
            field: "embedding".to_string(),
            source_field: "embedding".to_string(),
            metadata: VectorIndexMetadata {
                provider: "manual".to_string(),
                model: "manual".to_string(),
                dimensions: 4,
                metric: DistanceMetric::Cosine,
                index_type: VectorIndexType::BruteForce,
                hnsw: None,
                hnsw_graph: None,
                ivfflat: None,
                ivfflat_training: None,
            },
        };
        cassie.midge.put_vector_index(record).unwrap();

        let result = cassie.midge.put_document(
            collection,
            Some("doc-1".to_string()),
            serde_json::json!({
                "embedding": [1.0, 2.0, 3.0],
            }),
        );

        // Assert
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("expects 4 dimensions"));
    });
}

#[test]
fn should_reload_generic_index_registry_after_restart() {
    // Arrange
    let config =
        crate::support_sql::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    let path = data_dir("generic_index_restart");
    let path_for_cleanup = path.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        // Act
        let cassie = Cassie::new_local_with_data_dir_and_config(&path, config.clone()).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();

        let collection = "generic_index_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "id".to_string(),
                    data_type: DataType::Int,
                    nullable: true,
                },
                FieldSchema {
                    name: "title".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
            ],
        };

        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .into_iter()
                .map(|field| (field.name, field.data_type))
                .collect(),
        );

        let record = IndexMeta {
            definition_semantics_version: 0,
            collection: collection.to_string(),
            name: "idx_generic_title".to_string(),
            field: "title".to_string(),
            fields: vec!["title".to_string()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique: true,
            options: BTreeMap::from_iter(vec![("case_sensitive".to_string(), "true".to_string())]),
        };
        cassie.midge.put_index(&record).unwrap();
        let stored_before_restart = cassie
            .midge
            .get_index(collection, "idx_generic_title")
            .unwrap()
            .expect("persisted index");
        assert_eq!(stored_before_restart.catalog_oid(), None);

        cassie.shutdown();
        drop(cassie);
        let restarted = Cassie::new_local_with_data_dir_and_config(&path, config).unwrap();
        restarted.startup().unwrap();

        // Assert
        let loaded = restarted
            .catalog
            .get_index(collection, "idx_generic_title")
            .expect("index should hydrate");
        let oid = loaded.catalog_oid().expect("hydrated legacy index OID");
        assert!(oid >= 0x8000_0000);
        let mut hydrated = record.clone();
        hydrated.set_catalog_oid_if_missing(oid);
        assert_eq!(loaded, hydrated);
        let stored = restarted
            .midge
            .get_index(collection, "idx_generic_title")
            .unwrap();
        assert_eq!(stored, Some(stored_before_restart));
        restarted.shutdown();
    });

    let _ = std::fs::remove_dir_all(path_for_cleanup);
}

#[test]
fn should_persist_fulltext_index_metadata_after_restart() {
    // Arrange
    let config =
        crate::support_sql::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    let path = data_dir("fulltext_index_restart");
    let path_for_cleanup = path.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async move {
        // Act
        let cassie = Cassie::new_local_with_data_dir_and_config(&path, config.clone()).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();

        let collection = "fulltext_restart_docs";
        let schema = Schema {
            fields: vec![
                FieldSchema {
                    name: "id".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
                FieldSchema {
                    name: "body".to_string(),
                    data_type: DataType::Text,
                    nullable: true,
                },
            ],
        };

        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .into_iter()
                .map(|field| (field.name, field.data_type))
                .collect(),
        );

        let expected = IndexMeta {
            definition_semantics_version: 0,
            collection: collection.to_string(),
            name: "idx_fulltext_body".to_string(),
            field: "body".to_string(),
            fields: vec!["body".to_string()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::FullText,
            unique: false,
            options: BTreeMap::from_iter(vec![
                ("boost".to_string(), "2".to_string()),
                ("k1".to_string(), "0.7".to_string()),
                ("b".to_string(), "0.2".to_string()),
            ]),
        };
        cassie.midge.put_index(&expected).unwrap();
        let stored_before_restart = cassie
            .midge
            .get_index(collection, "idx_fulltext_body")
            .unwrap()
            .expect("persisted index");
        assert_eq!(stored_before_restart.catalog_oid(), None);

        cassie.shutdown();
        drop(cassie);

        let restarted = Cassie::new_local_with_data_dir_and_config(&path, config).unwrap();
        restarted.startup().unwrap();

        // Assert
        let loaded = restarted
            .catalog
            .get_index(collection, "idx_fulltext_body")
            .expect("index should hydrate");
        let oid = loaded.catalog_oid().expect("hydrated legacy index OID");
        assert!(oid >= 0x8000_0000);
        let mut hydrated = expected.clone();
        hydrated.set_catalog_oid_if_missing(oid);
        assert_eq!(loaded, hydrated);
        let stored = restarted
            .midge
            .get_index(collection, "idx_fulltext_body")
            .unwrap();
        assert_eq!(stored, Some(stored_before_restart));
        restarted.shutdown();
    });

    let _ = std::fs::remove_dir_all(path_for_cleanup);
}
