use super::*;
#[test]
fn should_hydrate_persisted_hnsw_graph_state_after_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("hnsw_graph_restart");
    {
        let cassie = Cassie::new_with_data_dir(&path).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        let collection = "hnsw_graph_restart";
        register_hnsw_collection(&cassie, collection);
        put_hnsw_document(&cassie, collection, "near", [1.0, 0.0, 0.0]);
        put_hnsw_document(&cassie, collection, "middle", [0.5, 0.5, 0.0]);
        put_hnsw_document(&cassie, collection, "far", [-1.0, 0.0, 0.0]);
        put_hnsw_index(&cassie, collection, 2);

        let stored = stored_hnsw_index(&cassie, collection);
        let graph = stored.metadata.hnsw_graph.expect("hnsw graph state");
        assert_eq!(graph.row_count, 3);
        assert_eq!(graph.dimensions, 3);
        assert_eq!(graph.metric, DistanceMetric::L2);
        assert!(graph.entry_point.is_some());
        assert_eq!(graph.nodes.len(), 3);
    }

    // Act
    let restarted = Cassie::new_with_data_dir(&path).unwrap();
    restarted.startup().unwrap();
    let stored = stored_hnsw_index(&restarted, "hnsw_graph_restart");

    // Assert
    let graph = stored
        .metadata
        .hnsw_graph
        .expect("hydrated hnsw graph state");
    assert_eq!(graph.row_count, 3);
    assert_eq!(graph.nodes.len(), 3);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_the_graph_of_an_earlier_version_at_startup() {
    // Arrange
    use_local_storage();
    let path = data_dir("hnsw_graph_version_restart");
    let collection = "hnsw_graph_version";
    let search = |cassie: &Cassie| {
        let session = cassie.create_session("tester", None);
        let result = cassie
            .execute_sql(
                &session,
                "SELECT id, vector_distance(embedding, '[1,0,0]') AS distance FROM hnsw_graph_version ORDER BY distance ASC LIMIT 1",
                vec![],
            )
            .unwrap();
        let executions = cassie.metrics()["vector"]["hnsw_executions"].as_u64();
        (result.rows()[0][0].clone(), executions.unwrap())
    };
    let outdated = {
        let cassie = Cassie::new_with_data_dir(&path).unwrap();
        crate::support_sql::install_vector_extension(&cassie);
        cassie.startup().unwrap();
        register_hnsw_collection(&cassie, collection);
        put_hnsw_document(&cassie, collection, "near", [1.0, 0.0, 0.0]);
        put_hnsw_document(&cassie, collection, "far", [-1.0, 0.0, 0.0]);
        put_hnsw_index(&cassie, collection, 2);
        let mut graph = stored_hnsw_index(&cassie, collection)
            .metadata
            .hnsw_graph
            .expect("graph");
        graph.version = 1;
        cassie
            .midge
            .put_vector_index_state(
                &canonical_hnsw_collection(collection),
                "embedding",
                cassie::embeddings::VectorIndexState {
                    built_generation: 0,
                    hnsw_graph: Some(graph),
                    ivfflat_training: None,
                },
            )
            .expect("graph of an earlier version");
        search(&cassie)
    };

    // Act
    let restarted = Cassie::new_with_data_dir(&path).unwrap();
    restarted.startup().unwrap();
    let rebuilt = search(&restarted);

    // Assert
    let near = Value::String("near".to_string());
    assert_eq!(outdated, (near.clone(), 0), "the old graph is not in use");
    assert_eq!(rebuilt, (near, 1), "the new graph is in use");

    let _ = std::fs::remove_dir_all(path);
}
