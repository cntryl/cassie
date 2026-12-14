//! Transactional DDL blocks in disjoint schemas commit over each other.
use super::*;

const LEFT: &str = "ddl_forms_left";
const RIGHT: &str = "ddl_forms_right";

/// Runs `block` for both schemas in open transactions after `setup`, commits
/// the right one and then the left one, and reads `observe` for the left
/// schema afterwards. `{s}` in each statement names the block's schema.
async fn commit_over_each_other(
    fixture: &str,
    setup: &[&str],
    block: &[&str],
    observe: &str,
) -> (Result<(), tokio_postgres::Error>, Vec<String>) {
    let server = CompatibilityServer::start(fixture).await;
    let (left, left_connection) = server.connect().await;
    let (right, right_connection) = server.connect().await;
    for schema in [LEFT, RIGHT] {
        let statements = std::iter::once(format!("CREATE SCHEMA {schema}"))
            .chain(setup.iter().map(|sql| sql.replace("{s}", schema)))
            .collect::<Vec<_>>();
        for statement in statements {
            left.batch_execute(&statement)
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
    }
    for (client, schema) in [(&left, LEFT), (&right, RIGHT)] {
        for statement in std::iter::once("BEGIN".to_owned())
            .chain(block.iter().map(|sql| sql.replace("{s}", schema)))
        {
            client
                .batch_execute(&statement)
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
    }
    right
        .batch_execute("COMMIT")
        .await
        .expect("commit the right block");
    let commit = left.batch_execute("COMMIT").await;
    let observed = right
        .query(&observe.replace("{s}", LEFT), &[])
        .await
        .expect("observe the left block")
        .iter()
        .map(|row| row.get::<_, Option<String>>(0).unwrap_or_default())
        .collect();
    drop((left, right));
    left_connection.await.expect("close first connection");
    server.shutdown(right_connection).await;
    (commit, observed)
}

#[test]
fn should_commit_disjoint_blocks_that_drop_an_index() {
    // Arrange
    let setup = [
        "CREATE TABLE {s}.a (id INT PRIMARY KEY, v TEXT)",
        "CREATE INDEX a_v_idx ON {s}.a (v)",
    ];

    // Act
    let (commit, indexes) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-drop-index",
        &setup,
        &["DROP INDEX {s}.a_v_idx"],
        "SELECT indexname::text FROM pg_indexes WHERE schemaname = '{s}' ORDER BY indexname",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(indexes, ["a_pkey"]);
}

#[test]
fn should_commit_disjoint_blocks_that_add_a_column() {
    // Arrange
    let setup = ["CREATE TABLE {s}.a (id INT PRIMARY KEY, v TEXT)"];

    // Act
    let (commit, columns) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-add-column",
        &setup,
        &["ALTER TABLE {s}.a ADD COLUMN w TEXT"],
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = '{s}' AND table_name = 'a' ORDER BY ordinal_position",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(columns, ["id", "v", "w"]);
}

#[test]
fn should_conflict_with_an_identity_restart_after_another_schema_commits() {
    // Arrange
    let setup = ["CREATE TABLE {s}.a (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY)"];

    // Act
    let (commit, _) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-identity-restart",
        &setup,
        &[
            "ALTER TABLE {s}.a ALTER COLUMN id RESTART WITH 100",
            "CREATE TABLE {s}.b (id INT PRIMARY KEY)",
        ],
        "SELECT 'observed'",
    ));

    // Assert
    let error = commit.expect_err("an unclassified sequence cursor change must not rebase");
    assert_eq!(db_error(&error).code().code(), "40001");
}

#[test]
fn should_commit_disjoint_blocks_that_create_a_bigserial_table() {
    // Arrange
    let block = ["CREATE TABLE {s}.a (id BIGSERIAL PRIMARY KEY, v TEXT)"];

    // Act
    let (commit, ids) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-bigserial",
        &[],
        &block,
        "INSERT INTO {s}.a (v) VALUES ('x') RETURNING id::text",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(ids, ["1"]);
}

#[test]
fn should_commit_disjoint_blocks_that_declare_a_volatile_default() {
    // Arrange
    let block = ["CREATE TABLE {s}.a (id INT PRIMARY KEY, at TIMESTAMPTZ DEFAULT now())"];

    // Act
    let (commit, stamped) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-volatile-default",
        &[],
        &block,
        "INSERT INTO {s}.a (id) VALUES (1) RETURNING (at IS NOT NULL)::text",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(stamped, ["true"]);
}

#[test]
fn should_commit_disjoint_blocks_that_declare_a_check_constraint() {
    // Arrange
    let block = ["CREATE TABLE {s}.a (id INT PRIMARY KEY CHECK (id > 0))"];

    // Act
    let (commit, checks) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-check",
        &[],
        &block,
        "SELECT constraint_type::text FROM information_schema.table_constraints \
         WHERE table_schema = '{s}' AND table_name = 'a' AND constraint_type = 'CHECK'",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(checks, ["CHECK"]);
}

#[test]
fn should_commit_disjoint_blocks_that_comment_on_a_new_table() {
    // Arrange
    let block = [
        "CREATE TABLE {s}.a (id INT PRIMARY KEY)",
        "COMMENT ON TABLE {s}.a IS 'projection of {s}'",
    ];

    // Act
    let (commit, comments) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-table-comment",
        &[],
        &block,
        "SELECT obj_description('{s}.a'::regclass, 'pg_class')::text",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(comments, [format!("projection of {LEFT}")]);
}

#[test]
fn should_commit_disjoint_blocks_that_comment_on_their_schema() {
    // Arrange
    let block = [
        "CREATE TABLE {s}.a (id INT PRIMARY KEY)",
        "COMMENT ON SCHEMA {s} IS 'owned by {s}'",
    ];

    // Act
    let (commit, comments) = current_thread_runtime().block_on(commit_over_each_other(
        "disjoint-schema-comment",
        &[],
        &block,
        "SELECT obj_description(oid, 'pg_namespace')::text FROM pg_namespace \
         WHERE nspname = '{s}'",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(comments, [format!("owned by {LEFT}")]);
}

#[test]
fn should_conflict_with_a_comment_on_a_table_whose_schema_changed() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("overlapping-comment").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA ddl_comment_shared",
                "CREATE TABLE ddl_comment_shared.a (id INT PRIMARY KEY)",
                "BEGIN",
                "COMMENT ON TABLE ddl_comment_shared.a IS 'staged'",
            ],
        )
        .await
        .expect("stage a comment in the shared schema");
        right
            .batch_execute("CREATE TABLE ddl_comment_shared.b (id INT PRIMARY KEY)")
            .await
            .expect("commit another table in the same schema");

        // Act
        let commit = left.batch_execute("COMMIT").await;

        // Assert
        let error = commit.expect_err("overlapping schema changes must not rebase");
        assert_eq!(db_error(&error).code().code(), "40001");
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}
