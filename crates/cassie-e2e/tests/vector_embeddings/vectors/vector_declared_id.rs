use cassie::types::Value;

#[test]
fn should_return_declared_id_from_vector_distance_top_k() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    crate::support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE vector_declared_docs (id INT, embedding VECTOR(2))",
            vec![],
        )
        .expect("create table");
    for (key, id, embedding) in [("a", 7, [1.0, 0.0]), ("b", 8, [0.0, 1.0])] {
        cassie
            .midge
            .put_document(
                "vector_declared_docs",
                Some(key.to_string()),
                serde_json::json!({"id": id, "embedding": embedding}),
            )
            .expect("put vector row");
    }

    // Act
    let declared = cassie
            .execute_sql(
                &session,
                "SELECT id, vector_distance(embedding, '[1,0]') AS distance FROM vector_declared_docs ORDER BY distance ASC LIMIT 1",
                vec![],
            )
            .expect("vector top-k with declared id");
    let identity = cassie
            .execute_sql(
                &session,
                "SELECT _id, vector_distance(embedding, '[1,0]') AS distance FROM vector_declared_docs ORDER BY distance ASC LIMIT 1",
                vec![],
            )
            .expect("vector top-k with row identity");

    // Assert
    assert_eq!(declared.rows()[0][0], Value::Int64(7));
    assert_eq!(identity.rows()[0][0], Value::String("a".to_string()));
}

/// Refs #2910
#[test]
fn should_return_a_column_whose_name_needs_quotes_from_a_vector_index() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    crate::support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE vector_quoted_docs (\"Key\" INT, embedding VECTOR(2))",
        "INSERT INTO vector_quoted_docs VALUES (7, '[1,0]'), (8, '[0,1]'), (9, '[5,5]')",
        "CREATE INDEX vector_quoted_idx ON vector_quoted_docs USING hnsw (embedding vector_l2_ops)",
    ] {
        cassie
            .execute_sql(&session, statement, vec![])
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    // Act
    let nearest = cassie
        .execute_sql(
            &session,
            "SELECT \"Key\", embedding <-> '[1,0]' AS distance FROM vector_quoted_docs \
             ORDER BY distance LIMIT 1",
            vec![],
        )
        .expect("nearest row");

    // Assert
    assert_eq!(nearest.rows(), [vec![Value::Int64(7), Value::Float64(0.0)]]);
}
