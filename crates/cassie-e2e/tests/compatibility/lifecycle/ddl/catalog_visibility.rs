use super::*;

fn assert_uncommitted_alter_visibility(
    alter: &Result<(), tokio_postgres::Error>,
    alter_sqlstate: Option<&str>,
    observations: Option<(i64, i64, i64)>,
    committed_value: &str,
) {
    assert!(
        alter.is_ok(),
        "PostgreSQL 18.6 permits ALTER TABLE in a transaction; got SQLSTATE {alter_sqlstate:?}"
    );
    let (owner_columns, observer_columns, observer_columns_after_rollback) =
        observations.expect("transactional ALTER visibility observations");
    assert_eq!(owner_columns, 1);
    assert_eq!(observer_columns, 0);
    assert_eq!(observer_columns_after_rollback, 0);
    assert_eq!(committed_value, "before");
}

async fn observe_uncommitted_alter(
    owner: &tokio_postgres::Client,
    observer: &tokio_postgres::Client,
) -> (
    Result<(), tokio_postgres::Error>,
    Option<String>,
    Option<(i64, i64, i64)>,
) {
    let alter = owner
        .batch_execute("ALTER TABLE compat_alter_catalog_visibility ADD COLUMN note TEXT")
        .await;
    let alter_sqlstate = alter
        .as_ref()
        .err()
        .map(|error| db_error(error).code().code().to_owned());
    let observations = if alter.is_ok() {
        owner
            .batch_execute(
                "UPDATE compat_alter_catalog_visibility SET note = 'staged' WHERE id = 1",
            )
            .await
            .expect("write through the transaction-local column");
        let owner_columns: i64 = owner
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_attribute a \
                 JOIN pg_catalog.pg_class c ON a.attrelid = c.oid \
                 JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid \
                 WHERE c.relname = 'compat_alter_catalog_visibility' AND n.nspname = 'public' \
                   AND a.attname = 'note' AND NOT a.attisdropped",
                &[],
            )
            .await
            .expect("inspect the ALTER in its creating transaction")
            .try_get(0)
            .expect("owner column count");
        let observer_columns: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_attribute a \
                 JOIN pg_catalog.pg_class c ON a.attrelid = c.oid \
                 JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid \
                 WHERE c.relname = 'compat_alter_catalog_visibility' AND n.nspname = 'public' \
                   AND a.attname = 'note' AND NOT a.attisdropped",
                &[],
            )
            .await
            .expect("inspect the catalog from an independent session")
            .try_get(0)
            .expect("observer column count before rollback");
        owner
            .batch_execute("ROLLBACK")
            .await
            .expect("roll back the column and its staged data");
        let observer_columns_after_rollback: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_attribute a \
                 JOIN pg_catalog.pg_class c ON a.attrelid = c.oid \
                 JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid \
                 WHERE c.relname = 'compat_alter_catalog_visibility' AND n.nspname = 'public' \
                   AND a.attname = 'note' AND NOT a.attisdropped",
                &[],
            )
            .await
            .expect("inspect the catalog after rollback")
            .try_get(0)
            .expect("observer column count after rollback");
        Some((
            owner_columns,
            observer_columns,
            observer_columns_after_rollback,
        ))
    } else {
        owner
            .batch_execute("ROLLBACK")
            .await
            .expect("recover after ALTER TABLE was rejected");
        None
    };
    (alter, alter_sqlstate, observations)
}

#[test]
fn should_publish_transactional_table_catalog_rows_after_commit() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("transactional_table_catalog_visibility").await;
        let (owner, owner_connection) = server.connect().await;
        let (observer, observer_connection) = server.connect().await;

        // Act
        owner
            .batch_execute("BEGIN")
            .await
            .expect("begin a transaction that will create a table");
        owner
            .batch_execute("CREATE TABLE compat_catalog_visibility_rows (id INT PRIMARY KEY)")
            .await
            .expect("create a table before committing its catalog row");
        owner
            .execute(
                "INSERT INTO compat_catalog_visibility_rows VALUES (18)",
                &[],
            )
            .await
            .expect("write to the transaction-local table");
        let owner_count: i64 = owner
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_class \
                 WHERE relname = 'compat_catalog_visibility_rows'",
                &[],
            )
            .await
            .expect("read the table catalog entry in its creating transaction")
            .try_get(0)
            .expect("owner catalog count");
        let observer_before_commit: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_class \
                 WHERE relname = 'compat_catalog_visibility_rows'",
                &[],
            )
            .await
            .expect("read the table catalog from an independent session")
            .try_get(0)
            .expect("observer catalog count before commit");
        owner
            .batch_execute("COMMIT")
            .await
            .expect("publish the table and its row at commit");
        let observer_after_commit: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_class \
                 WHERE relname = 'compat_catalog_visibility_rows'",
                &[],
            )
            .await
            .expect("read the committed table catalog entry")
            .try_get(0)
            .expect("observer catalog count after commit");
        let committed_row = observer
            .query_one("SELECT id FROM compat_catalog_visibility_rows", &[])
            .await
            .expect("read the row after its table was committed");

        // Assert
        assert_eq!(owner_count, 1);
        assert_eq!(observer_before_commit, 0);
        assert_eq!(observer_after_commit, 1);
        assert_eq!(committed_row.get::<_, i32>(0), 18);

        drop((owner, observer));
        server.shutdown(owner_connection).await;
        observer_connection.abort();
        let _ = observer_connection.await;
    });
}

#[test]
fn should_hide_uncommitted_alter_from_other_sessions() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("transactional_alter_catalog_visibility").await;
        let (owner, owner_connection) = server.connect().await;
        let (observer, observer_connection) = server.connect().await;
        execute_statements(
            &owner,
            &[
                "CREATE TABLE compat_alter_catalog_visibility (id INT PRIMARY KEY, value TEXT)",
                "INSERT INTO compat_alter_catalog_visibility VALUES (1, 'before')",
            ],
        )
        .await
        .expect("create and seed the table before the transaction");
        owner
            .batch_execute("BEGIN")
            .await
            .expect("begin the transactional ALTER");

        // Act
        let (alter, alter_sqlstate, observations) =
            observe_uncommitted_alter(&owner, &observer).await;
        let committed_value: String = observer
            .query_one(
                "SELECT value FROM compat_alter_catalog_visibility WHERE id = 1",
                &[],
            )
            .await
            .expect("read the original row after rollback")
            .try_get(0)
            .expect("original row value");

        // Assert
        drop((owner, observer));
        server.shutdown(owner_connection).await;
        observer_connection.abort();
        let _ = observer_connection.await;
        assert_uncommitted_alter_visibility(
            &alter,
            alter_sqlstate.as_deref(),
            observations,
            &committed_value,
        );
    });
}

#[test]
fn should_hide_uncommitted_table_drop_from_other_sessions_until_rollback() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("transactional_drop_catalog_visibility").await;
        let (owner, owner_connection) = server.connect().await;
        let (observer, observer_connection) = server.connect().await;
        execute_statements(
            &owner,
            &[
                "CREATE TABLE compat_drop_catalog_visibility \
                 (id INT PRIMARY KEY, value TEXT NOT NULL)",
                "INSERT INTO compat_drop_catalog_visibility VALUES (1, 'retained')",
            ],
        )
        .await
        .expect("create and seed the table before the transactional DROP");
        owner
            .batch_execute("BEGIN")
            .await
            .expect("begin the transaction that will drop the table");

        // Act
        owner
            .batch_execute("DROP TABLE compat_drop_catalog_visibility")
            .await
            .expect("drop the table inside the open transaction");
        let observer_relations: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_catalog.pg_class \
                 WHERE relname = 'compat_drop_catalog_visibility' AND relkind = 'r'",
                &[],
            )
            .await
            .expect("inspect table catalog visibility from another session")
            .try_get(0)
            .expect("observer relation count before rollback");
        owner
            .batch_execute("ROLLBACK")
            .await
            .expect("roll back the uncommitted table drop");
        let restored_row = observer
            .query_one(
                "SELECT id, value FROM compat_drop_catalog_visibility ORDER BY id",
                &[],
            )
            .await
            .expect("read the table after rollback restores it");

        // Assert
        assert_eq!(observer_relations, 1);
        assert_eq!(restored_row.get::<_, i32>(0), 1);
        assert_eq!(restored_row.get::<_, String>(1), "retained");

        drop((owner, observer));
        server.shutdown(owner_connection).await;
        observer_connection.abort();
        let _ = observer_connection.await;
    });
}

pub(super) async fn connect_ddl_reopen_fixture(
    server: &crate::support_pgwire::PgwireServer,
) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
    let (client, connection) = tokio_postgres::Config::new()
        .host("127.0.0.1")
        .port(server.addr.port())
        .user("root")
        .password(support::test_root_password())
        .dbname("postgres")
        .connect(NoTls)
        .await
        .expect("connect to the local fixture");
    let connection = tokio::spawn(async move { connection.await.expect("serve DDL connection") });
    (client, connection)
}

async fn read_disjoint_ddl_rows(client: &tokio_postgres::Client) -> (i32, i32, i32) {
    let left = client
        .query_one("SELECT id FROM ddl_left.items", &[])
        .await
        .expect("read the left rebuilt table");
    let right = client
        .query_one("SELECT id FROM ddl_right.items", &[])
        .await
        .expect("read the right rebuilt table");
    let later = client
        .query_one("SELECT id FROM ddl_left.later_items", &[])
        .await
        .expect("read the table staged after the right commit");
    (left.get(0), right.get(0), later.get(0))
}

pub(super) fn open_ddl_fixture(path: &std::path::Path) -> Cassie {
    let config = support::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    let cassie =
        Cassie::new_local_with_data_dir_and_config(path, config).expect("open local DDL fixture");
    cassie.startup().expect("start local DDL fixture");
    cassie
}

#[test]
fn should_recover_staggered_table_creations_in_one_existing_schema() {
    use super::concurrent_ddl_blocks::{commit_shared_blocks, shared_indexes, SHARED_INDEXES};

    // Arrange
    let runtime = current_thread_runtime();
    let directory = cassie_test_support::support_temp_dirs::IsolatedDataDir::new("shared-ddl");
    let cassie = open_ddl_fixture(directory.path());
    let tables = ["a_2_0", "a_2_1", "b_2_0", "b_2_1"];

    // Act
    runtime.block_on(async {
        let server = crate::support_pgwire::spawn_server(cassie.clone()).await;
        let (left, left_connection) = connect_ddl_reopen_fixture(&server).await;
        let (right, right_connection) = connect_ddl_reopen_fixture(&server).await;
        commit_shared_blocks(&left, &right, true).await;
        for name in tables {
            left.batch_execute(&format!("INSERT INTO shared.{name} VALUES (1, '{name}')"))
                .await
                .expect("write to the committed table");
        }
        drop((left, right));
        left_connection.await.expect("close left connection");
        right_connection.await.expect("close right connection");
        server.stop().await;
    });
    // Drop tasks canceled by the server before reacquiring the writer lease.
    drop(runtime);
    cassie.shutdown();
    drop(cassie);
    let reopened = open_ddl_fixture(directory.path());
    let runtime = current_thread_runtime();
    let (indexes, rows) = runtime.block_on(async {
        let server = crate::support_pgwire::spawn_server(reopened.clone()).await;
        let (client, connection) = connect_ddl_reopen_fixture(&server).await;
        let indexes = shared_indexes(&client).await;
        let mut rows = Vec::new();
        for name in tables {
            let row = client
                .query_one(&format!("SELECT v FROM shared.{name} WHERE id = 1"), &[])
                .await
                .expect("read the recovered table");
            rows.push(row.get::<_, String>(0));
        }
        drop(client);
        connection.await.expect("close reopened connection");
        server.stop().await;
        (indexes, rows)
    });
    reopened.shutdown();

    // Assert
    assert_eq!(indexes, SHARED_INDEXES);
    assert_eq!(rows, tables);
}

#[test]
fn should_recover_both_disjoint_schema_rebuilds_after_reopen() {
    // Arrange
    let runtime = current_thread_runtime();
    let directory = cassie_test_support::support_temp_dirs::IsolatedDataDir::new("disjoint-ddl");
    let open = || open_ddl_fixture(directory.path());
    let cassie = open();

    // Act
    let before_restart = runtime.block_on(async {
        let server = crate::support_pgwire::spawn_server(cassie.clone()).await;
        let (left, left_connection) = connect_ddl_reopen_fixture(&server).await;
        let (right, right_connection) = connect_ddl_reopen_fixture(&server).await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_left",
                "CREATE SCHEMA ddl_right",
                "CREATE TABLE ddl_left.items (id INT PRIMARY KEY)",
                "CREATE TABLE ddl_right.items (id INT PRIMARY KEY)",
                "BEGIN",
                "DROP TABLE ddl_left.items",
                "CREATE TABLE ddl_left.items (id INT PRIMARY KEY)",
                "INSERT INTO ddl_left.items VALUES (11)",
            ],
        )
        .await
        .expect("stage the left rebuild");
        execute_statements(
            &right,
            &[
                "BEGIN",
                "DROP TABLE ddl_right.items",
                "CREATE TABLE ddl_right.items (id INT PRIMARY KEY)",
                "INSERT INTO ddl_right.items VALUES (22)",
                "COMMIT",
            ],
        )
        .await
        .expect("acknowledge the right rebuild while left remains open");
        execute_statements(
            &left,
            &[
                "CREATE TABLE ddl_left.later_items (id INT PRIMARY KEY)",
                "INSERT INTO ddl_left.later_items VALUES (33)",
                "COMMIT",
            ],
        )
        .await
        .expect("acknowledge the left rebuild without erasing the right rebuild");
        let rows = read_disjoint_ddl_rows(&right).await;
        drop((left, right));
        left_connection.await.expect("close left connection");
        right_connection.await.expect("close right connection");
        server.stop().await;
        rows
    });
    drop(runtime);
    cassie.shutdown();
    drop(cassie);
    let reopened = open();
    let runtime = current_thread_runtime();
    let after_restart = runtime.block_on(async {
        let server = crate::support_pgwire::spawn_server(reopened.clone()).await;
        let (client, connection) = connect_ddl_reopen_fixture(&server).await;
        let rows = read_disjoint_ddl_rows(&client).await;
        drop(client);
        connection.await.expect("close reopened connection");
        server.stop().await;
        rows
    });
    reopened.shutdown();

    // Assert
    assert_eq!(before_restart, (11, 22, 33));
    assert_eq!(after_restart, before_restart);
}

#[test]
fn should_discard_staged_catalog_changes_after_overlapping_commit() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("overlapping-ddl").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_shared",
                "BEGIN",
                "CREATE TABLE ddl_shared.items (id INT PRIMARY KEY)",
                "CREATE TABLE ddl_shared.only_left (id INT PRIMARY KEY)",
                "INSERT INTO ddl_shared.items VALUES (11)",
            ],
        )
        .await
        .expect("stage both left relations");
        execute_statements(
            &right,
            &[
                "BEGIN",
                "CREATE TABLE ddl_shared.items (id INT PRIMARY KEY)",
                "INSERT INTO ddl_shared.items VALUES (22)",
                "COMMIT",
            ],
        )
        .await
        .expect("commit the overlapping relation from the second session");

        // Act
        let error = left
            .batch_execute("COMMIT")
            .await
            .expect_err("overlapping catalog publication must be retryable");
        let visible = left
            .query_one("SELECT id FROM ddl_shared.items", &[])
            .await
            .expect("same session reads the winner after failed COMMIT");
        let absent = right
            .query("SELECT id FROM ddl_shared.only_left", &[])
            .await
            .expect_err("the other staged relation must roll back");

        // Assert
        assert_eq!(db_error(&error).code().code(), "40001");
        assert_eq!(visible.get::<_, i32>(0), 22);
        assert_eq!(db_error(&absent).code().code(), "42P01");
        drop((left, right));
        left_connection.await.expect("close left connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_conflict_with_a_rebuilt_foreign_key_target_in_another_schema() {
    // Arrange
    let runtime = current_thread_runtime();
    runtime.block_on(async {
        let server = CompatibilityServer::start("foreign-key-ddl-dependency").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_child",
                "CREATE SCHEMA ddl_parent",
                "CREATE TABLE ddl_parent.items (id INT PRIMARY KEY)",
                "BEGIN",
                "CREATE TABLE ddl_child.items \
                 (id INT PRIMARY KEY, parent_id INT REFERENCES ddl_parent.items(id))",
            ],
        )
        .await
        .expect("stage a table with a dependency on the original parent");
        execute_statements(
            &right,
            &[
                "BEGIN",
                "DROP TABLE ddl_parent.items",
                "CREATE TABLE ddl_parent.items (id INT PRIMARY KEY)",
                "COMMIT",
            ],
        )
        .await
        .expect("replace the parent in the independent session");

        // Act
        let error = left
            .batch_execute("COMMIT")
            .await
            .expect_err("reject the outdated dependency");
        let absent = right
            .query("SELECT id FROM ddl_child.items", &[])
            .await
            .expect_err("failed publication preserves the original catalog boundary");

        // Assert
        assert_eq!(db_error(&error).code().code(), "40001");
        assert_eq!(db_error(&absent).code().code(), "42P01");
        drop((left, right));
        left_connection.await.expect("close left connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_conflict_when_ctas_source_changes_after_staging_the_output() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("ctas-ddl-dependency").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ctas_left",
                "CREATE SCHEMA ctas_right",
                "CREATE TABLE ctas_right.source (id INT)",
                "BEGIN",
                "CREATE TABLE ctas_left.copied AS SELECT id FROM ctas_right.source WITH NO DATA",
            ],
        )
        .await
        .expect("stage CTAS dependent on the original source descriptor");
        execute_statements(
            &right,
            &[
                "BEGIN",
                "DROP TABLE ctas_right.source",
                "CREATE TABLE ctas_right.source (id TEXT)",
                "COMMIT",
            ],
        )
        .await
        .expect("publish a different source identity and descriptor");

        // Act
        let commit = left
            .batch_execute("COMMIT")
            .await
            .expect_err("the staged CTAS relied on the old source");
        let absent = right
            .query("SELECT id FROM ctas_left.copied", &[])
            .await
            .expect_err("the failed CTAS commit must leave no output");

        // Assert
        assert_eq!(db_error(&commit).code().code(), "40001");
        assert_eq!(db_error(&absent).code().code(), "42P01");
        drop((left, right));
        left_connection.await.expect("close CTAS owner connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_preserve_revocation_during_disjoint_catalog_publication() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("ddl-permission-publication").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &right,
            &[
                "CREATE SCHEMA auth_ddl_left",
                "CREATE SCHEMA auth_ddl_right",
                "CREATE TABLE auth_ddl_right.existing (id INT)",
                "CREATE ROLE auth_ddl_reader LOGIN PASSWORD 'test-ddl-reader'",
                "GRANT USAGE ON SCHEMA auth_ddl_right TO auth_ddl_reader",
                "GRANT SELECT ON TABLE auth_ddl_right.existing TO auth_ddl_reader",
            ],
        )
        .await
        .expect("seed independent DDL schemas and a reader's privilege");
        let (reader, reader_connection) = tokio_postgres::Config::new()
            .host("127.0.0.1")
            .port(server.addr.port())
            .dbname("postgres")
            .user("auth_ddl_reader")
            .password("test-ddl-reader")
            .connect(NoTls)
            .await
            .expect("connect the granted reader");
        let reader_connection = tokio::spawn(async move {
            reader_connection.await.expect("serve reader connection");
        });
        reader
            .query("SELECT id FROM auth_ddl_right.existing", &[])
            .await
            .expect("reader can use the granted privilege before revocation");
        execute_statements(
            &left,
            &["BEGIN", "CREATE TABLE auth_ddl_left.pending (id INT)"],
        )
        .await
        .expect("stage an unrelated table using the older grant snapshot");
        execute_statements(
            &right,
            &[
                "REVOKE SELECT ON TABLE auth_ddl_right.existing FROM auth_ddl_reader",
                "CREATE TABLE auth_ddl_right.committed (id INT)",
            ],
        )
        .await
        .expect("change the shared authorization dependency and independent schema");

        // Act
        let commit = left
            .batch_execute("COMMIT")
            .await
            .expect_err("authorization drift blocks rebasing the staged catalog");
        let denied = reader
            .query("SELECT id FROM auth_ddl_right.existing", &[])
            .await
            .expect_err("the revocation remains effective after the failed commit");
        let absent = right
            .query("SELECT id FROM auth_ddl_left.pending", &[])
            .await
            .expect_err("the failed catalog commit must roll back its changes");

        // Assert
        assert_eq!(db_error(&commit).code().code(), "40001");
        assert_eq!(db_error(&denied).code().code(), "42501");
        assert_eq!(db_error(&absent).code().code(), "42P01");
        drop((left, right, reader));
        left_connection.await.expect("close owner connection");
        reader_connection.await.expect("close reader connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_publish_staged_table_membership_after_an_independent_create() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("concurrent-pure-create").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_create_left",
                "CREATE SCHEMA ddl_create_right",
                "BEGIN",
                "CREATE TABLE ddl_create_left.t1 (id INT PRIMARY KEY)",
            ],
        )
        .await
        .expect("stage the first table and its collection membership");
        right
            .batch_execute("CREATE TABLE ddl_create_right.t1 (id INT PRIMARY KEY)")
            .await
            .expect("autocommit the other schema's table before the left transaction");

        // Act
        execute_statements(
            &left,
            &[
                "CREATE TABLE ddl_create_left.t2 (id INT PRIMARY KEY)",
                "COMMIT",
            ],
        )
        .await
        .expect("publish left table membership against the now-current directory");
        let entries = right
            .query(
                "SELECT table_schema, table_name FROM information_schema.tables \
             WHERE table_schema IN ('ddl_create_left', 'ddl_create_right') \
             ORDER BY table_schema, table_name",
                &[],
            )
            .await
            .expect("read all three independently published tables");

        // Assert
        let names = entries
            .iter()
            .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                ("ddl_create_left".to_owned(), "t1".to_owned()),
                ("ddl_create_left".to_owned(), "t2".to_owned()),
                ("ddl_create_right".to_owned(), "t1".to_owned()),
            ]
        );
        let stored = server.cassie.midge.list_collections();
        for table in [
            "postgres.ddl_create_left.t1",
            "postgres.ddl_create_left.t2",
            "postgres.ddl_create_right.t1",
        ] {
            assert!(
                stored.iter().any(|name| name == table),
                "missing {table} from storage"
            );
        }
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_preserve_disjoint_namespace_membership_during_concurrent_create() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("concurrent-namespace-create").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(&left, &["BEGIN", "CREATE SCHEMA ddl_namespace_left"])
            .await.expect("stage the first namespace");
        right.batch_execute("CREATE SCHEMA ddl_namespace_right").await
            .expect("autocommit the independent namespace");

        // Act
        left.batch_execute("COMMIT").await.expect("commit the first namespace");
        let rows = right.query(
            "SELECT schema_name FROM information_schema.schemata \
             WHERE schema_name IN ('ddl_namespace_left', 'ddl_namespace_right') ORDER BY schema_name", &[],
        ).await.expect("read both namespace entries");

        // Assert
        let names = rows.iter().map(|row| row.get::<_, String>(0)).collect::<Vec<_>>();
        assert_eq!(names, ["ddl_namespace_left", "ddl_namespace_right"]);
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_commit_concurrent_indexed_table_blocks_in_disjoint_schemas() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("disjoint-table-index-blocks").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        let block = |schema: &str| {
            [
                "BEGIN".to_owned(),
                format!("CREATE TABLE {schema}.a (id INT PRIMARY KEY, v TEXT)"),
                format!("CREATE TABLE {schema}.b (id INT PRIMARY KEY, v TEXT)"),
                format!("CREATE INDEX ON {schema}.a (v)"),
            ]
        };
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_block_left",
                "CREATE SCHEMA ddl_block_right",
            ],
        )
        .await
        .expect("create both projector schemas");
        for (client, schema) in [(&left, "ddl_block_left"), (&right, "ddl_block_right")] {
            for statement in block(schema) {
                client
                    .batch_execute(&statement)
                    .await
                    .unwrap_or_else(|error| panic!("{statement}: {error}"));
            }
        }

        // Act
        let right_commit = right.batch_execute("COMMIT").await;
        let left_commit = left.batch_execute("COMMIT").await;
        let indexes = right
            .query(
                "SELECT c.oid::bigint, n.nspname::text, c.relname::text \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind = 'i' AND n.nspname IN ('ddl_block_left', 'ddl_block_right') \
                 ORDER BY n.nspname, c.relname",
                &[],
            )
            .await
            .expect("read both schemas' indexes");

        // Assert
        right_commit.expect("commit the right block");
        left_commit.expect("commit the left block over the right one");
        let names = indexes
            .iter()
            .map(|row| (row.get::<_, String>(1), row.get::<_, String>(2)))
            .collect::<Vec<_>>();
        assert_eq!(names.len(), 6, "{names:?}");
        assert!(
            names
                .iter()
                .filter(|(schema, _)| schema == "ddl_block_left")
                .count()
                == 3,
            "{names:?}"
        );
        let oids = indexes
            .iter()
            .map(|row| row.get::<_, i64>(0))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(oids.len(), indexes.len(), "index OIDs collide: {names:?}");
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_conflict_with_an_index_block_over_a_table_changed_in_its_schema() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("overlapping-index-blocks").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_index_shared",
                "CREATE TABLE ddl_index_shared.a (id INT PRIMARY KEY, v TEXT)",
                "BEGIN",
                "CREATE INDEX ON ddl_index_shared.a (v)",
            ],
        )
        .await
        .expect("stage an index in the shared schema");
        right
            .batch_execute("CREATE TABLE ddl_index_shared.b (id INT PRIMARY KEY)")
            .await
            .expect("commit another table in the same schema");

        // Act
        let commit = left.batch_execute("COMMIT").await;
        let indexes = right
            .query(
                "SELECT count(*) FROM pg_indexes WHERE schemaname = 'ddl_index_shared' \
                 AND indexname = 'a_v_idx'",
                &[],
            )
            .await
            .expect("read the shared schema's indexes");

        // Assert
        let error = commit.expect_err("overlapping schema changes must not rebase");
        assert_eq!(db_error(&error).code().code(), "40001");
        assert_eq!(indexes[0].get::<_, i64>(0), 0);
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}
