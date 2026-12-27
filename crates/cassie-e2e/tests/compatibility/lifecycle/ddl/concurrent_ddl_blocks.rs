//! Conflict and publication behavior of concurrent transactional DDL blocks.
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
        "SELECT constraint_name::text FROM information_schema.table_constraints \
         WHERE table_schema = '{s}' AND table_name = 'a' AND constraint_type = 'CHECK' \
         ORDER BY constraint_name",
    ));

    // Assert
    commit.expect("commit the left block over the right one");
    assert_eq!(checks, ["a_id_check", "a_id_not_null"]);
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

/// Stage the two projector blocks from #1896 on the same catalog snapshot.
pub(super) async fn commit_shared_blocks(
    left: &tokio_postgres::Client,
    right: &tokio_postgres::Client,
    early_commit: bool,
) {
    execute_statements(
        left,
        &[
            "CREATE SCHEMA IF NOT EXISTS shared",
            "BEGIN",
            "CREATE TABLE IF NOT EXISTS shared.a_2_0 (id INT PRIMARY KEY, v TEXT)",
        ],
    )
    .await
    .expect("stage the first table on the left");
    execute_statements(
        right,
        &[
            "BEGIN",
            "CREATE TABLE IF NOT EXISTS shared.a_2_1 (id INT PRIMARY KEY, v TEXT)",
        ],
    )
    .await
    .expect("stage the first table on the right");
    execute_statements(
        left,
        &[
            "CREATE TABLE IF NOT EXISTS shared.b_2_0 (id INT PRIMARY KEY, v TEXT)",
            "CREATE INDEX IF NOT EXISTS a_2_0_v ON shared.a_2_0 (v)",
        ],
    )
    .await
    .expect("finish staging the left block");
    if early_commit {
        left.batch_execute("COMMIT").await.expect("commit early");
    }
    execute_statements(
        right,
        &[
            "CREATE TABLE IF NOT EXISTS shared.b_2_1 (id INT PRIMARY KEY, v TEXT)",
            "CREATE INDEX IF NOT EXISTS a_2_1_v ON shared.a_2_1 (v)",
        ],
    )
    .await
    .expect("finish staging the right block");
    if !early_commit {
        left.batch_execute("COMMIT").await.expect("commit first");
    }
    right.batch_execute("COMMIT").await.expect("commit second");
}

pub(super) async fn shared_indexes(client: &tokio_postgres::Client) -> Vec<String> {
    client
        .query(
            "SELECT indexname::text FROM pg_indexes WHERE schemaname = 'shared' ORDER BY indexname",
            &[],
        )
        .await
        .expect("read the committed indexes")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

pub(super) const SHARED_INDEXES: [&str; 6] = [
    "a_2_0_pkey",
    "a_2_0_v",
    "a_2_1_pkey",
    "a_2_1_v",
    "b_2_0_pkey",
    "b_2_1_pkey",
];

#[test]
fn should_commit_disjoint_indexed_table_blocks_in_one_existing_schema() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("shared-indexed-tables").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;

        // Act
        commit_shared_blocks(&left, &right, false).await;
        let indexes = shared_indexes(&left).await;

        // Assert
        assert_eq!(indexes, SHARED_INDEXES);
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_retry_a_shared_schema_block_that_reuses_a_published_relation_name() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("shared-name-clashes").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        left.batch_execute("CREATE SCHEMA shared")
            .await
            .expect("create schema");
        let cases: [(&str, &[&str]); 5] = [
            (
                "CREATE TABLE IF NOT EXISTS shared.same_table (id INT PRIMARY KEY)",
                &["CREATE TABLE IF NOT EXISTS shared.same_table (id INT PRIMARY KEY)"],
            ),
            (
                "CREATE INDEX IF NOT EXISTS same_index ON shared.pending (v)",
                &[
                    "CREATE TABLE shared.winner (id INT PRIMARY KEY, v TEXT)",
                    "CREATE INDEX IF NOT EXISTS same_index ON shared.winner (v)",
                ],
            ),
            (
                "CREATE INDEX generated_pkey ON shared.pending (v)",
                &["CREATE TABLE shared.generated (id INT PRIMARY KEY)"],
            ),
            (
                "CREATE TABLE shared.index_first (id INT PRIMARY KEY)",
                &[
                    "CREATE TABLE shared.indexed (id INT PRIMARY KEY, v TEXT)",
                    "CREATE INDEX index_first ON shared.indexed (v)",
                ],
            ),
            (
                "CREATE INDEX table_first ON shared.pending (v)",
                &["CREATE TABLE shared.table_first (id INT PRIMARY KEY)"],
            ),
        ];

        // Act
        for (pending, published) in cases {
            execute_statements(
                &left,
                &[
                    "BEGIN",
                    "CREATE TABLE shared.pending (id INT PRIMARY KEY, v TEXT)",
                    pending,
                ],
            )
            .await
            .expect("stage the pending block");
            right
                .batch_execute("BEGIN")
                .await
                .expect("begin the winning block");
            execute_statements(&right, published)
                .await
                .expect("stage the winning block");
            right
                .batch_execute("COMMIT")
                .await
                .expect("commit the winning block");
            let commit = left.batch_execute("COMMIT").await;
            let pending_table = right.query("SELECT id FROM shared.pending", &[]).await;

            // Assert
            let error = commit.expect_err("a table or index name was taken");
            assert_eq!(db_error(&error).code().code(), "40001", "{pending}");
            let absent = pending_table.expect_err("the pending block must roll back");
            assert_eq!(db_error(&absent).code().code(), "42P01", "{pending}");
        }
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_publish_disjoint_ownership_writes_with_new_tables_in_the_default_schema() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("shared-ownership-writes").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE TABLE receipts (id INT PRIMARY KEY, prepared INT NOT NULL)",
                "INSERT INTO receipts VALUES (1, 0), (2, 0)",
                "CREATE TABLE ownership (table_name TEXT PRIMARY KEY, owner_id INT NOT NULL)",
            ],
        )
        .await
        .expect("create the shared metadata tables");
        for (client, id) in [(&left, 1), (&right, 2)] {
            execute_statements(client, &[
                "BEGIN ISOLATION LEVEL READ COMMITTED",
                &format!("UPDATE receipts SET prepared = 1 WHERE id = {id} AND prepared = 0"),
                &format!("INSERT INTO ownership VALUES ('items_{id}', {id}) ON CONFLICT (table_name) DO NOTHING"),
                &format!("DROP TABLE IF EXISTS items_{id}"),
                &format!("CREATE TABLE items_{id} (id INT PRIMARY KEY, v TEXT)"),
                &format!("CREATE INDEX items_{id}_v ON items_{id} (v)"),
            ]).await.expect("stage a distinct claim and its table");
        }

        // Act
        left.batch_execute("COMMIT").await.expect("commit the first owner");
        right.batch_execute("COMMIT").await.expect("commit the second owner");
        let claims = left.query(
            "SELECT o.table_name::text FROM ownership o JOIN receipts r ON o.owner_id = r.id \
             WHERE r.prepared = 1 ORDER BY o.table_name",
            &[],
        ).await.expect("read both ownership claims");

        // Assert
        let names = claims.iter().map(|row| row.get::<_, String>(0)).collect::<Vec<_>>();
        assert_eq!(names, ["items_1", "items_2"]);
        for name in names {
            left.batch_execute(&format!("INSERT INTO {name} VALUES (1, 'ready')"))
                .await.expect("write through the committed owner table");
        }
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_preserve_existing_references_when_adding_unrelated_indexed_tables() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("shared-stable-references").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA shared",
                "CREATE SEQUENCE shared.child_ids",
                "CREATE TABLE shared.parent (id INT PRIMARY KEY)",
                "CREATE TABLE shared.child (id BIGINT DEFAULT nextval('shared.child_ids') PRIMARY KEY, \
                 p INT REFERENCES shared.parent(id))",
                "INSERT INTO shared.parent VALUES (7)",
            ],
        )
        .await
        .expect("establish the original references");

        // Act
        commit_shared_blocks(&left, &right, false).await;
        let indexes = shared_indexes(&right).await;
        let row = left
            .query_one("INSERT INTO shared.child (p) VALUES (7) RETURNING id", &[])
            .await
            .expect("use the existing sequence default");
        let missing = right
            .batch_execute("INSERT INTO shared.child (p) VALUES (8)")
            .await;

        // Assert
        let mut expected = SHARED_INDEXES.to_vec();
        expected.extend(["child_pkey", "parent_pkey"]);
        assert_eq!(indexes, expected);
        assert_eq!(row.get::<_, i64>(0), 1);
        let error = missing.expect_err("the original foreign key must still be enforced");
        assert_eq!(db_error(&error).code().code(), "23503");
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

#[test]
fn should_retry_shared_table_publications_with_contested_dependencies() {
    // Arrange
    current_thread_runtime().block_on(async {
        let server = CompatibilityServer::start("shared-reference-conflicts").await;
        let (left, left_connection) = server.connect().await;
        let (right, right_connection) = server.connect().await;
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA shared",
                "CREATE SCHEMA targets",
                "CREATE SEQUENCE targets.ids",
                "CREATE TABLE targets.parent (id INT PRIMARY KEY)",
                "CREATE TABLE shared.child (id INT PRIMARY KEY, p INT REFERENCES targets.parent(id))",
            ],
        )
        .await
        .expect("establish a cross-schema dependency");
        let cases = [
            (
                "CREATE TABLE shared.fk (id INT PRIMARY KEY, p INT REFERENCES targets.parent(id))",
                "CREATE TABLE shared.fresh (id INT PRIMARY KEY)",
            ),
            (
                "CREATE TABLE shared.plain (id INT PRIMARY KEY)",
                "CREATE TABLE shared.generated (id BIGINT DEFAULT nextval('targets.ids') PRIMARY KEY)",
            ),
            (
                "CREATE TABLE shared.another (id INT PRIMARY KEY)",
                "ALTER TABLE targets.parent ADD COLUMN note TEXT",
            ),
        ];

        // Act
        for (pending, published) in cases {
            execute_statements(&left, &["BEGIN", pending])
                .await
                .expect("stage a table");
            right.batch_execute(published).await.expect("publish the competing definition");
            let commit = left.batch_execute("COMMIT").await;

            // Assert
            let error = commit.expect_err("a dependency keeps the original conflict boundary");
            assert_eq!(db_error(&error).code().code(), "40001", "{published}");
        }
        drop((left, right));
        left_connection.await.expect("close first connection");
        server.shutdown(right_connection).await;
    });
}

const CREATE_LEFT: &str = "CREATE TABLE guarded.l (id INT PRIMARY KEY)";
const TRUNCATE_ITEMS: &str = "TRUNCATE TABLE guarded.items";

struct TruncatePublication {
    staged_rows: usize,
    commit: Result<(), tokio_postgres::Error>,
    tables: Vec<String>,
    rows: Vec<(i32, String)>,
}

async fn publish_over_concurrent_insert(block: &[&str]) -> TruncatePublication {
    let server = CompatibilityServer::start("shared-truncate").await;
    let (left, left_connection) = server.connect().await;
    let (right, right_connection) = server.connect().await;
    execute_statements(
        &left,
        &[
            "CREATE SCHEMA guarded",
            "CREATE TABLE guarded.items (id INT PRIMARY KEY, v TEXT)",
            "INSERT INTO guarded.items VALUES (1, 'one')",
            "BEGIN",
        ],
    )
    .await
    .expect("start with one committed item");
    execute_statements(&left, block)
        .await
        .expect("stage the left block");
    let read_items = "SELECT id, v FROM guarded.items ORDER BY id";
    let staged_rows = left
        .query(read_items, &[])
        .await
        .expect("read the staged items")
        .len();
    execute_statements(
        &right,
        &[
            "BEGIN",
            "CREATE TABLE guarded.r (id INT PRIMARY KEY)",
            "INSERT INTO guarded.items VALUES (2, 'two')",
            "COMMIT",
        ],
    )
    .await
    .expect("publish the right table and its insert");

    let commit = left.batch_execute("COMMIT").await;
    let tables = right
        .query(
            "SELECT table_name::text FROM information_schema.tables \
             WHERE table_schema = 'guarded' ORDER BY table_name",
            &[],
        )
        .await
        .expect("read committed tables")
        .iter()
        .map(|row| row.get(0))
        .collect();
    let rows = right
        .query(read_items, &[])
        .await
        .expect("read committed items")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    drop((left, right));
    left_connection.await.expect("close first connection");
    server.shutdown(right_connection).await;
    TruncatePublication {
        staged_rows,
        commit,
        tables,
        rows,
    }
}

#[test]
fn should_reject_a_staged_truncate_during_table_publication() {
    // Arrange
    let runtime = current_thread_runtime();
    let orders = [[TRUNCATE_ITEMS, CREATE_LEFT], [CREATE_LEFT, TRUNCATE_ITEMS]];

    // Act
    for block in orders {
        let result = runtime.block_on(publish_over_concurrent_insert(&block));

        // Assert
        assert_eq!(result.staged_rows, 0);
        let error = result.commit.expect_err("a range deletion cannot rebase");
        assert_eq!(db_error(&error).code().code(), "40001", "{block:?}");
        assert_eq!(result.tables, ["items", "r"]);
        assert_eq!(result.rows, [(1, "one".to_owned()), (2, "two".to_owned())]);
    }
}

#[test]
fn should_allow_independent_table_publication_after_rolling_back_a_truncate() {
    // Arrange
    let block = [
        CREATE_LEFT,
        "SAVEPOINT spare",
        TRUNCATE_ITEMS,
        "ROLLBACK TO SAVEPOINT spare",
    ];

    // Act
    let result = current_thread_runtime().block_on(publish_over_concurrent_insert(&block));

    // Assert
    assert_eq!(result.staged_rows, 1);
    result
        .commit
        .expect("the savepoint restored the independent table creation");
    assert_eq!(result.tables, ["items", "l", "r"]);
    assert_eq!(result.rows, [(1, "one".to_owned()), (2, "two".to_owned())]);
}

#[derive(Debug, PartialEq, Eq)]
struct ClaimPublication {
    tables: Vec<String>,
    indexes: Vec<String>,
    left_rows: usize,
    winner: (i32, String),
}

async fn read_claim_publication(client: &tokio_postgres::Client) -> ClaimPublication {
    let tables = client
        .query(
            "SELECT table_name::text FROM information_schema.tables \
             WHERE table_schema = 'shared' ORDER BY table_name",
            &[],
        )
        .await
        .expect("read the committed tables")
        .iter()
        .map(|row| row.get(0))
        .collect();
    let indexes = shared_indexes(client).await;
    let left_rows = client
        .query("SELECT id FROM shared.l", &[])
        .await
        .expect("read the new table after the competing claim was discarded")
        .len();
    let row = client
        .query_one("SELECT id, code FROM shared.claims", &[])
        .await
        .expect("exactly one winning claim");
    ClaimPublication {
        tables,
        indexes,
        left_rows,
        winner: (row.get(0), row.get(1)),
    }
}

#[test]
fn should_recover_staged_ddl_when_conflict_resolution_discards_the_only_row() {
    use super::catalog_visibility::{connect_ddl_reopen_fixture, open_ddl_fixture};

    // Arrange
    let runtime = current_thread_runtime();
    let directory = cassie_test_support::support_temp_dirs::IsolatedDataDir::new("ddl-empty-retry");
    let cassie = open_ddl_fixture(directory.path());

    // Act
    let (proposed, before_restart) = runtime.block_on(async {
        let server = crate::support_pgwire::spawn_server(cassie.clone()).await;
        let (left, left_connection) = connect_ddl_reopen_fixture(&server).await;
        let (right, right_connection) = connect_ddl_reopen_fixture(&server).await;
        // A standalone unique index lets both proposals reach commit resolution.
        execute_statements(
            &left,
            &[
                "CREATE SCHEMA shared",
                "CREATE TABLE shared.claims (id INT PRIMARY KEY, code TEXT)",
                "CREATE UNIQUE INDEX ux_code ON shared.claims (code)",
                "BEGIN",
                "CREATE TABLE shared.l (id INT PRIMARY KEY, tag TEXT)",
                "CREATE INDEX l_tag ON shared.l (tag)",
            ],
        )
        .await
        .expect("stage the left table and index");
        execute_statements(
            &right,
            &[
                "BEGIN",
                "CREATE TABLE shared.r (id INT PRIMARY KEY)",
                "INSERT INTO shared.claims VALUES (1, 'same') ON CONFLICT (code) DO NOTHING",
            ],
        )
        .await
        .expect("stage the winning claim");
        left.batch_execute(
            "INSERT INTO shared.claims VALUES (2, 'same') ON CONFLICT (code) DO NOTHING",
        )
        .await
        .expect("stage the competing claim");
        let proposed = left
            .query_one("SELECT id FROM shared.claims", &[])
            .await
            .expect("read the uncommitted proposal")
            .get::<_, i32>(0);
        right
            .batch_execute("COMMIT")
            .await
            .expect("commit the winner");
        left.batch_execute("COMMIT")
            .await
            .expect("commit the left DDL");
        let published = read_claim_publication(&right).await;
        drop((left, right));
        left_connection.await.expect("close left connection");
        right_connection.await.expect("close right connection");
        server.stop().await;
        (proposed, published)
    });
    drop(runtime);
    cassie.shutdown();
    drop(cassie);
    let reopened = open_ddl_fixture(directory.path());
    let runtime = current_thread_runtime();
    let after_restart = runtime.block_on(async {
        let server = crate::support_pgwire::spawn_server(reopened.clone()).await;
        let (client, connection) = connect_ddl_reopen_fixture(&server).await;
        let published = read_claim_publication(&client).await;
        drop(client);
        connection.await.expect("close reopened connection");
        server.stop().await;
        published
    });
    reopened.shutdown();

    // Assert
    assert_eq!(proposed, 2);
    assert_eq!(before_restart.tables, ["claims", "l", "r"]);
    assert_eq!(
        before_restart.indexes,
        ["claims_pkey", "l_pkey", "l_tag", "r_pkey", "ux_code"]
    );
    assert_eq!(before_restart.left_rows, 0);
    assert_eq!(before_restart.winner, (1, "same".to_owned()));
    assert_eq!(after_restart, before_restart);
}
