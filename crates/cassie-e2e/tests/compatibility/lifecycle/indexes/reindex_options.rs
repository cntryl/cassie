use super::*;

#[test]
fn should_reindex_with_explicit_nonconcurrent_options_while_preserving_rows() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("reindex_index_options").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_reindex_options_rows (id INT PRIMARY KEY, payload TEXT)",
                "INSERT INTO compat_reindex_options_rows VALUES \
                   (3, 'gamma'), (1, 'alpha'), (2, 'beta')",
                "CREATE INDEX compat_reindex_options_idx \
                   ON compat_reindex_options_rows (payload)",
            ],
        )
        .await
        .expect("create indexed rows for the option-bearing REINDEX statement");
        let before = client
            .query(
                "SELECT id, payload FROM compat_reindex_options_rows \
                 ORDER BY payload, id",
                &[],
            )
            .await
            .expect("read rows before index maintenance");

        // Act
        client
            .batch_execute(
                "REINDEX (VERBOSE FALSE, CONCURRENTLY FALSE) \
                 INDEX compat_reindex_options_idx",
            )
            .await
            .expect("rebuild the index with explicit PostgreSQL REINDEX options");
        let after = client
            .query(
                "SELECT id, payload FROM compat_reindex_options_rows \
                 ORDER BY payload, id",
                &[],
            )
            .await
            .expect("read rows after index maintenance");
        let index_valid: bool = client
            .query_one(
                "SELECT index_state.indisvalid \
                 FROM pg_catalog.pg_index AS index_state \
                 JOIN pg_catalog.pg_class AS index_class \
                   ON index_class.oid = index_state.indexrelid_oid \
                 WHERE index_class.relname = 'compat_reindex_options_idx'",
                &[],
            )
            .await
            .expect("read rebuilt index validity")
            .try_get(0)
            .expect("index validity flag");

        // Assert
        let rows = |rows: &[tokio_postgres::Row]| {
            rows.iter()
                .map(|row| (row.get::<_, i32>(0), row.get::<_, String>(1)))
                .collect::<Vec<_>>()
        };
        let expected = vec![
            (1, "alpha".to_owned()),
            (2, "beta".to_owned()),
            (3, "gamma".to_owned()),
        ];
        assert_eq!(rows(&before), expected);
        assert_eq!(rows(&after), expected);
        assert!(index_valid);

        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_preserve_partial_index_results_after_reindex_with_null_keys() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("reindex_partial_null_keys").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_reindex_partial_rows \
                   (id INT PRIMARY KEY, key_value INT, active BOOLEAN NOT NULL)",
                "INSERT INTO compat_reindex_partial_rows VALUES \
                   (1, NULL, TRUE), (2, NULL, FALSE), (3, 5, TRUE), \
                   (4, 5, FALSE), (5, 9, TRUE)",
                "CREATE INDEX compat_reindex_partial_idx \
                   ON compat_reindex_partial_rows (key_value ASC NULLS FIRST) \
                   WHERE active",
            ],
        )
        .await
        .expect("create active and excluded rows with NULL and non-NULL keys");
        let active_before = client
            .query(
                "SELECT id, key_value FROM compat_reindex_partial_rows \
                 WHERE active ORDER BY key_value ASC NULLS FIRST, id LIMIT 10",
                &[],
            )
            .await
            .expect("read partial-index rows before rebuilding");
        let nulls_before = client
            .query(
                "SELECT id, key_value FROM compat_reindex_partial_rows \
                 WHERE key_value IS NULL ORDER BY id",
                &[],
            )
            .await
            .expect("read all NULL-key rows before rebuilding");

        // Act
        client
            .batch_execute("REINDEX INDEX compat_reindex_partial_idx")
            .await
            .expect("rebuild the partial index");
        let active_after = client
            .query(
                "SELECT id, key_value FROM compat_reindex_partial_rows \
                 WHERE active ORDER BY key_value ASC NULLS FIRST, id LIMIT 10",
                &[],
            )
            .await
            .expect("read partial-index rows after rebuilding");
        let nulls_after = client
            .query(
                "SELECT id, key_value FROM compat_reindex_partial_rows \
                 WHERE key_value IS NULL ORDER BY id",
                &[],
            )
            .await
            .expect("read all NULL-key rows after rebuilding");

        // Assert
        let rows = |rows: &[tokio_postgres::Row]| {
            rows.iter()
                .map(|row| (row.get::<_, i32>(0), row.get::<_, Option<i32>>(1)))
                .collect::<Vec<_>>()
        };
        let expected_active = vec![(1, None), (3, Some(5)), (5, Some(9))];
        let expected_nulls = vec![(1, None), (2, None)];
        assert_eq!(rows(&active_before), expected_active);
        assert_eq!(rows(&active_after), expected_active);
        assert_eq!(rows(&nulls_before), expected_nulls);
        assert_eq!(rows(&nulls_after), expected_nulls);

        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_reject_reindex_inside_an_explicit_transaction() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("reindex_explicit_transaction").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE compat_reindex_transaction_rows \
                   (id INT PRIMARY KEY, payload TEXT)",
                "INSERT INTO compat_reindex_transaction_rows VALUES (1, 'committed')",
                "CREATE INDEX compat_reindex_transaction_idx \
                   ON compat_reindex_transaction_rows (payload)",
            ],
        )
        .await
        .expect("create a committed row and its scalar index");
        client
            .batch_execute("BEGIN")
            .await
            .expect("begin a transaction before attempting reindex");
        client
            .batch_execute("INSERT INTO compat_reindex_transaction_rows VALUES (2, 'staged')")
            .await
            .expect("stage a row that must not leak into the durable index");

        // Act
        let error = client
            .batch_execute("REINDEX INDEX compat_reindex_transaction_idx")
            .await
            .expect_err("REINDEX is not selected for explicit transactions");
        let sqlstate = db_error(&error).code().code().to_owned();
        client
            .batch_execute("ROLLBACK")
            .await
            .expect("roll back the transaction rejected for REINDEX");
        let visible_rows = client
            .query(
                "SELECT id, payload FROM compat_reindex_transaction_rows ORDER BY id",
                &[],
            )
            .await
            .expect("read committed table rows after rollback");

        // Assert
        assert_eq!(sqlstate, "0A000");
        assert_eq!(visible_rows.len(), 1);
        assert_eq!(visible_rows[0].get::<_, i32>(0), 1);
        assert_eq!(visible_rows[0].get::<_, String>(1), "committed");

        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_enforce_exact_jsonb_uniqueness_at_publication() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("jsonb-unique-index").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE jsonb_build_rows (id INT PRIMARY KEY, key_value JSONB)",
                "INSERT INTO jsonb_build_rows VALUES (1, '2'), (2, '2.0')",
                "CREATE TABLE jsonb_write_rows (id INT PRIMARY KEY, key_value JSONB)",
                "CREATE UNIQUE INDEX jsonb_write_uq ON jsonb_write_rows (key_value)",
                "INSERT INTO jsonb_write_rows VALUES (1, '{\"a\":[2.0, 1e2]}'), \n                  (2, NULL), (3, NULL), (4, 'null'), (5, '{\"a\":[2.0, 101]}'), \n                  (6, '9007199254740992.0'), (7, '9007199254740993.0')",
            ],
        )
        .await
        .expect("seed exact and distinct JSONB values");

        // Act
        for sql in [
            "CREATE UNIQUE INDEX jsonb_build_uq ON jsonb_build_rows (key_value)",
            "INSERT INTO jsonb_write_rows VALUES (8, '{\"a\":[2, 100.00]}')",
            "UPDATE jsonb_write_rows SET key_value = '{\"a\":[2e0, 100]}' WHERE id = 5",
            "INSERT INTO jsonb_write_rows VALUES (8, 'null')",
        ] {
            let error = client.batch_execute(sql).await.expect_err("duplicate JSONB key");
            assert_eq!(db_error(&error).code().code(), "23505", "{sql}");
        }
        let skipped = client
            .execute("INSERT INTO jsonb_write_rows VALUES (8, '{\"a\":[2, 100]}') \
                      ON CONFLICT (key_value) DO NOTHING", &[])
            .await
            .expect("use the normalized unique reservation as an arbiter");
        let rows = client.query(
            "SELECT id, key_value IS NULL, key_value = 'null'::JSONB \
             FROM jsonb_write_rows ORDER BY id", &[])
            .await.expect("read acknowledged rows after conflicts");
        let distinct = client.query_one(
            "SELECT key_value = '{\"a\":[2,101]}'::JSONB FROM jsonb_write_rows WHERE id = 5", &[])
            .await.expect("check the rejected update left the row unchanged");

        // Assert
        assert_eq!(skipped, 0);
        assert_eq!(rows.iter().map(|row| row.get::<_, i32>(0)).collect::<Vec<_>>(),
                   vec![1, 2, 3, 4, 5, 6, 7]);
        assert!(rows[1].get::<_, bool>(1));
        assert!(rows[2].get::<_, bool>(1));
        assert!(!rows[3].get::<_, bool>(1));
        assert_eq!(rows[3].get::<_, Option<bool>>(2), Some(true));
        assert!(distinct.get::<_, bool>(0));
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_serialize_concurrent_writes_to_equivalent_jsonb_keys() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("jsonb-unique-commit").await;
        let (owner, owner_connection) = server.connect().await;
        let (contender, contender_connection) = server.connect().await;
        execute_statements(
            &owner,
            &[
                "CREATE TABLE jsonb_concurrent_rows (id INT PRIMARY KEY, key_value JSONB)",
                "CREATE UNIQUE INDEX jsonb_concurrent_uq ON jsonb_concurrent_rows (key_value)",
                "INSERT INTO jsonb_concurrent_rows VALUES (1, '0')",
                "BEGIN",
                "UPDATE jsonb_concurrent_rows SET key_value = '[2.0]' WHERE id = 1",
            ],
        )
        .await
        .expect("stage a changed JSONB key in the update transaction");
        execute_statements(
            &contender,
            &[
                "BEGIN",
                "INSERT INTO jsonb_concurrent_rows VALUES (2, '[2]')",
            ],
        )
        .await
        .expect("stage the equivalent key in the insert transaction");

        // Act
        let (updated, inserted) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                owner.batch_execute("COMMIT"),
                contender.batch_execute("COMMIT")
            )
        })
        .await
        .expect("both publications finish before the deadline");
        let rows = owner
            .query(
                "SELECT id, key_value = '[2]'::JSONB, key_value = '0'::JSONB \
                 FROM jsonb_concurrent_rows ORDER BY id",
                &[],
            )
            .await
            .expect("read the committed rows after both attempts");

        // Assert
        // A standalone UNIQUE index arbitrates on publication. Both writes
        // staged successfully, but only one can commit the equivalent key.
        let (violation, expected) = match (updated, inserted) {
            (Ok(()), Err(error)) => (error, vec![(1, true, false)]),
            (Err(error), Ok(())) => (error, vec![(1, false, true), (2, true, false)]),
            (updated, inserted) => {
                panic!("one competing write must commit: update={updated:?}, insert={inserted:?}")
            }
        };
        assert_eq!(db_error(&violation).code().code(), "23505");
        let actual = rows
            .iter()
            .map(|row| {
                (
                    row.get::<_, i32>(0),
                    row.get::<_, bool>(1),
                    row.get::<_, bool>(2),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        drop((owner, contender));
        owner_connection.await.expect("close the update connection");
        server.shutdown(contender_connection).await;
    });
}

fn install_legacy_jsonb_index(cassie: &Cassie, table: &str, name: &str) -> u64 {
    let collection = format!("postgres.public.{table}");
    let relation_id = cassie
        .midge
        .collection_metadata(&collection)
        .expect("read the legacy table metadata")
        .expect("legacy table")
        .storage_id;
    let generation = cassie
        .midge
        .allocate_object_id()
        .expect("allocate old physical index ID");
    let mut index = cassie::catalog::IndexMeta {
        definition_semantics_version: 1,
        collection,
        name: name.to_string(),
        field: "key_value".to_string(),
        fields: vec!["key_value".to_string()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: cassie::catalog::IndexKind::Scalar,
        unique: true,
        options: std::collections::BTreeMap::new(),
    };
    index.set_storage_ids(relation_id, generation);
    index
        .set_reservation_generation(generation)
        .expect("old index generation");
    index.set_catalog_oid_if_missing(u32::try_from(generation).expect("test catalog OID"));
    let key = cassie_storage::key_codec::encode_key(
        b"index",
        &[b"postgres", b"public", table.as_bytes(), name.as_bytes()],
    );
    cassie
        .midge
        .raw_put(
            cassie_storage::adapter::StorageFamily::Data,
            &key,
            &serde_json::to_vec(&index).expect("encode legacy metadata"),
        )
        .expect("persist legacy index without the exact JSONB key marker");
    generation
}

fn open_jsonb_index_fixture(path: &std::path::Path) -> Cassie {
    let config = support::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    let cassie =
        Cassie::new_local_with_data_dir_and_config(path, config).expect("local index fixture");
    cassie.startup().expect("start local index fixture");
    cassie
}

fn index_fixture_rows(
    cassie: &Cassie,
    session: &cassie::app::CassieSession,
    table: &str,
) -> Vec<Vec<cassie::types::Value>> {
    cassie
        .execute_sql(
            session,
            &format!("SELECT id FROM {table} WHERE key_value = '2'::JSONB ORDER BY id"),
            vec![],
        )
        .expect("read authoritative JSONB keys")
        .rows()
        .to_vec()
}

fn jsonb_index_state(
    cassie: &Cassie,
    session: &cassie::app::CassieSession,
    name: &str,
) -> Vec<Vec<cassie::types::Value>> {
    let sql = format!(
        "SELECT pi.indisvalid, pi.indisready FROM pg_catalog.pg_index pi \
         JOIN pg_catalog.pg_class pc ON pc.oid = pi.indexrelid_oid WHERE pc.relname = '{name}'"
    );
    cassie
        .execute_sql(session, &sql, vec![])
        .expect("read JSONB index validity")
        .rows()
        .to_vec()
}

fn storage_layout_marker(cassie: &Cassie) -> Option<Vec<u8>> {
    cassie
        .midge
        .raw_get(
            cassie_storage::adapter::StorageFamily::Schema,
            &cassie_storage::key_codec::encode_key(b"layout", &[b"version"]),
        )
        .expect("read minimum storage reader marker")
}

#[test]
fn should_rebuild_fenced_legacy_jsonb_indexes_from_authoritative_rows() {
    // Arrange
    use cassie::types::Value;
    let directory =
        cassie_test_support::support_temp_dirs::IsolatedDataDir::new("legacy-jsonb-unique");
    let cassie = open_jsonb_index_fixture(directory.path());
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE legacy_jsonb_good (id INT PRIMARY KEY, key_value JSONB)",
        "CREATE TABLE legacy_jsonb_bad (id INT PRIMARY KEY, key_value JSONB)",
        "INSERT INTO legacy_jsonb_good VALUES (1, '2.0'), (2, NULL)",
        "INSERT INTO legacy_jsonb_bad VALUES (1, '2.0'), (2, '2')",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("seed legacy authoritative rows");
    }
    let legacy = install_legacy_jsonb_index(&cassie, "legacy_jsonb_good", "legacy_jsonb_good_uq");
    let invalid = install_legacy_jsonb_index(&cassie, "legacy_jsonb_bad", "legacy_jsonb_bad_uq");
    drop(session);
    cassie.shutdown();
    drop(cassie);

    // Act
    let upgraded = open_jsonb_index_fixture(directory.path());
    let session = upgraded.create_session("tester", None);
    let legacy_rows = index_fixture_rows(&upgraded, &session, "legacy_jsonb_good");
    let legacy_index_state = jsonb_index_state(&upgraded, &session, "legacy_jsonb_good_uq");
    let marker_before = storage_layout_marker(&upgraded);
    let write_error = upgraded
        .execute_sql(
            &session,
            "INSERT INTO legacy_jsonb_good VALUES (3, '3')",
            vec![],
        )
        .expect_err("legacy generation must refuse affected writes");
    let rebuild_error = upgraded
        .execute_sql(&session, "REINDEX INDEX legacy_jsonb_bad_uq", vec![])
        .expect_err("the authoritative rows have equal JSONB keys");
    let marker_after_duplicate = storage_layout_marker(&upgraded);
    upgraded
        .execute_sql(&session, "REINDEX TABLE legacy_jsonb_good", vec![])
        .expect("rebuild valid legacy index");
    let rebuilt_index_state = jsonb_index_state(&upgraded, &session, "legacy_jsonb_good_uq");
    drop(session);
    upgraded.shutdown();
    drop(upgraded);
    let reopened = open_jsonb_index_fixture(directory.path());
    let session = reopened.create_session("tester", None);
    let duplicate = reopened
        .execute_sql(
            &session,
            "INSERT INTO legacy_jsonb_good VALUES (3, '2')",
            vec![],
        )
        .expect_err("reopened exact generation must reject equivalent writes");
    let good = reopened
        .midge
        .get_index("legacy_jsonb_good", "legacy_jsonb_good_uq")
        .expect("read current index")
        .expect("corrected index");
    let bad = reopened
        .midge
        .get_index("legacy_jsonb_bad", "legacy_jsonb_bad_uq")
        .expect("read old index")
        .expect("failed rebuild leaves old index metadata for repair");

    // Assert
    assert_eq!(
        legacy_index_state,
        vec![vec![Value::Bool(false), Value::Bool(false)]]
    );
    assert_eq!(
        rebuilt_index_state,
        vec![vec![Value::Bool(true), Value::Bool(true)]]
    );
    assert_eq!(marker_after_duplicate, marker_before);
    assert_eq!(
        storage_layout_marker(&reopened).as_deref(),
        Some(b"cassie-midge-layout-v5-jsonb-index-keys".as_slice())
    );
    assert_eq!(write_error.sql_state(), "55000");
    assert_eq!(rebuild_error.sql_state(), "23505");
    assert_eq!(duplicate.sql_state(), "23505");
    assert_ne!(good.storage_id(), Some(legacy));
    assert_eq!(good.catalog_oid(), u32::try_from(legacy).ok());
    assert_eq!(bad.storage_id(), Some(invalid));
    assert_eq!(legacy_rows, vec![vec![Value::Int64(1)]]);
    assert_eq!(
        index_fixture_rows(&reopened, &session, "legacy_jsonb_good"),
        legacy_rows
    );
    assert_eq!(
        index_fixture_rows(&reopened, &session, "legacy_jsonb_bad"),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
    drop(session);
    reopened.shutdown();
}

#[test]
fn should_attach_exact_jsonb_uniqueness_to_existing_rows() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("jsonb-column-constraint").await;
        let (client, connection) = server.connect().await;
        execute_statements(&client, &[
            "CREATE TABLE jsonb_constraint_rows (id INT PRIMARY KEY, key_value JSONB)",
            "INSERT INTO jsonb_constraint_rows VALUES (1, '9007199254740992.0'), (2, '9007199254740993.0')",
        ]).await.expect("seed distinct JSONB numbers beyond float precision");

        // Act
        client.batch_execute(
            "ALTER TABLE jsonb_constraint_rows ADD CONSTRAINT jsonb_constraint_uniq UNIQUE (key_value)"
        ).await.expect("anchor the new constraint in the exact unique generation");
        let duplicate = client.execute(
            "INSERT INTO jsonb_constraint_rows VALUES (3, '9007199254740993')", &[]
        ).await.expect_err("exact numeric equivalence remains enforced");
        let status = client.query_one(
            "SELECT pi.indisvalid, pi.indisready FROM pg_catalog.pg_index pi              JOIN pg_catalog.pg_class pc ON pc.oid = pi.indexrelid_oid WHERE pc.relname = 'jsonb_constraint_uniq'", &[]
        ).await.expect("read the attached index validity without restart");

        // Assert
        assert_eq!(db_error(&duplicate).code().code(), "23505");
        assert!(status.get::<_, bool>(0));
        assert!(status.get::<_, bool>(1));
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_enforce_exact_jsonb_uniqueness_for_expression_keys() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("jsonb-expression-index").await;
        let (client, connection) = server.connect().await;
        execute_statements(
            &client,
            &[
                "CREATE TABLE jsonb_expr_build (id INT PRIMARY KEY, raw_key TEXT)",
                "INSERT INTO jsonb_expr_build VALUES (1, '[2.00]'), (2, '[2]')",
                "CREATE TABLE jsonb_expr_rows (id INT PRIMARY KEY, raw_key TEXT)",
                "CREATE UNIQUE INDEX jsonb_expr_uniq ON jsonb_expr_rows ((raw_key::JSONB))",
                "INSERT INTO jsonb_expr_rows VALUES (1, '[2.00]'), (2, NULL), (3, 'null')",
            ],
        )
        .await
        .expect("publish a typed expression key generation");

        // Act
        let build = client
            .batch_execute(
                "CREATE UNIQUE INDEX jsonb_expr_build_uq ON jsonb_expr_build ((raw_key::JSONB))",
            )
            .await
            .expect_err("build must reject equal expression keys");
        let duplicate = client
            .execute("INSERT INTO jsonb_expr_rows VALUES (4, '[2]')", &[])
            .await
            .expect_err("canonicalize a JSONB-valued expression");
        let distinct = client
            .execute("INSERT INTO jsonb_expr_rows VALUES (4, NULL)", &[])
            .await
            .expect("SQL NULL remains distinct");

        let strings = client
            .execute(
                r#"INSERT INTO jsonb_expr_rows VALUES (5, '"[2.00]"'), (6, '"[2]"')"#,
                &[],
            )
            .await
            .expect("JSON strings retain their text and stay distinct from arrays");

        // Assert
        assert_eq!(db_error(&build).code().code(), "23505");
        assert_eq!(db_error(&duplicate).code().code(), "23505");
        assert_eq!(strings, 2);
        assert_eq!(distinct, 1);
        drop(client);
        server.shutdown(connection).await;
    });
}

#[test]
fn should_resolve_nullable_jsonb_conflict_targets_inside_a_transaction() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("jsonb-null-conflict-target").await;
        let (client, connection) = server.connect().await;
        execute_statements(&client, &[
            "CREATE TABLE jsonb_null_rows (id INT PRIMARY KEY, key_value JSONB)",
            "CREATE UNIQUE INDEX jsonb_null_uniq ON jsonb_null_rows (key_value) NULLS NOT DISTINCT",
            "INSERT INTO jsonb_null_rows VALUES (1, NULL), (2, 'null')",
            "BEGIN",
        ]).await.expect("store SQL NULL and JSON null as two distinct keys");

        // Act
        let sql_null = client
            .execute(
                "INSERT INTO jsonb_null_rows VALUES (3, NULL) ON CONFLICT DO NOTHING",
                &[],
            )
            .await
            .expect("recognize the SQL NULL reservation in an explicit transaction");
        let json_null = client
            .execute(
                "INSERT INTO jsonb_null_rows VALUES (4, 'null') ON CONFLICT DO NOTHING",
                &[],
            )
            .await
            .expect("recognize the separate JSON null reservation");
        client
            .batch_execute("COMMIT")
            .await
            .expect("finish the transaction");

        // Assert
        assert_eq!((sql_null, json_null), (0, 0));
        drop(client);
        server.shutdown(connection).await;
    });
}
