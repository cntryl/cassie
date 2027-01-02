//! What read models keep across a restart of a server on local storage.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

/// A server directory that is removed at the end of the test.
struct Directory(String);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server {
    cassie: Cassie,
    session: CassieSession,
}

impl Server {
    fn open(directory: &Directory) -> Self {
        let cassie = crate::support_sql::new_local_cassie(&directory.0).expect("open");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        Self { cassie, session }
    }

    fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }
}

/// Runs `statements` and stops the server.
fn stored(label: &str, statements: &[&str]) -> Directory {
    let directory = Directory(crate::support_sql::data_dir(label));
    let server = Server::open(&directory);
    for sql in statements {
        server.rows(sql);
    }
    drop(server);
    directory
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// Refs #2389.
#[test]
fn should_find_every_spelling_of_a_partition_after_a_restart() {
    // Arrange
    let directory = stored(
        "partition-spelling-restart",
        &[
            "CREATE TABLE e1 (tenant NUMERIC, ts TIMESTAMP)",
            "CREATE INDEX e1_ts ON e1 USING time_series (ts) WITH (bucket_width = '1 day', \
             partition_by = tenant)",
            "INSERT INTO e1 VALUES (1, '2026-01-01'), (1.0, '2026-01-02'), (1.00, \
             '2026-01-03')",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let rows = server.rows(
        "SELECT count(*) FROM e1 WHERE tenant = 1 AND ts >= '2026-01-01' AND ts < '2026-02-01'",
    );

    // Assert
    assert_eq!(rows, [[Value::Int64(3)]]);
}

/// Refs #2395.
#[test]
fn should_keep_calculated_json_as_json_after_a_restart() {
    // Arrange
    let directory = stored(
        "matview-json-restart",
        &[
            "CREATE TABLE g (x INT)",
            "INSERT INTO g VALUES (1)",
            "CREATE MATERIALIZED VIEW m AS SELECT jsonb_build_object('a', x) AS doc FROM g",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let rows = server.rows("SELECT jsonb_typeof(doc) FROM m");

    // Assert
    assert_eq!(rows, [[text("object")]]);
}

/// Refs #2415.
#[test]
fn should_keep_the_columns_of_a_view_over_star_after_a_restart() {
    // Arrange
    let directory = stored(
        "view-star-restart",
        &[
            "CREATE TABLE g (x INT, y TEXT)",
            "CREATE VIEW v AS SELECT * FROM g",
            "ALTER TABLE g ADD COLUMN z INT",
            "INSERT INTO g VALUES (1, 'a', 3)",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let rows = server.rows("SELECT * FROM v");

    // Assert
    assert_eq!(rows, [[Value::Int64(1), text("a")]]);
}

/// Refs #2506.
#[test]
fn should_keep_a_retention_policy_on_its_renamed_column_after_a_restart() {
    // Arrange
    let directory = stored(
        "retention-rename-restart",
        &[
            "CREATE TABLE e (id INT PRIMARY KEY, expires_at TIMESTAMP)",
            "INSERT INTO e VALUES (1, '2000-01-01')",
            "CREATE RETENTION POLICY kp ON e USING expires_at RETAIN FOR '1 day'",
            "ALTER TABLE e RENAME COLUMN expires_at TO keep_until",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let listed = server.rows("SELECT timestamp_field FROM pg_catalog.pg_retention_policies");
    server.rows("ENFORCE RETENTION POLICY kp AT '2026-01-01T00:00:00Z'");

    // Assert
    assert_eq!(listed, [[text("keep_until")]]);
    assert_eq!(server.rows("SELECT count(*) FROM e"), [[Value::Int64(0)]]);
}

/// Refs #2599.
#[test]
fn should_not_answer_from_a_truncated_projection_after_a_restart() {
    // Arrange
    let directory = stored(
        "truncate-projection-restart",
        &[
            "CREATE TABLE ev (id INT PRIMARY KEY, amount INT)",
            "INSERT INTO ev VALUES (1, 10)",
            "CREATE MATERIALIZED PROJECTION ev_p WITH (analytical = true) AS SELECT id, amount \
             FROM ev",
            "TRUNCATE ev",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let rows = server.rows("SELECT id, amount FROM ev");
    let state = server.rows("SELECT state FROM pg_catalog.pg_materialized_projections");

    // Assert
    assert!(rows.is_empty(), "{rows:?}");
    assert_eq!(state, [[text("stale")]]);
}

/// Refs #2504.
#[test]
fn should_refresh_a_rollup_after_a_type_change_across_a_restart() {
    // Arrange
    let directory = stored(
        "rollup-type-restart",
        &[
            "CREATE TABLE r2 (id INT PRIMARY KEY, g TEXT, n INT, at TIMESTAMPTZ)",
            "INSERT INTO r2 VALUES (1, 'a', 1, '2024-03-10 01:00+00')",
            "CREATE ROLLUP rr ON r2 USING time_bucket('1 day', at) GROUP BY g AGGREGATES \
             SUM(n) AS sn",
            "ALTER TABLE r2 ALTER COLUMN n TYPE NUMERIC(8,2)",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let refreshed = server
        .cassie
        .execute_sql(&server.session, "REFRESH ROLLUP rr", vec![]);

    // Assert
    assert!(refreshed.is_ok(), "{:?}", refreshed.err());
}

const CREATE_EVENTS: &str = "CREATE TABLE ev (id INT PRIMARY KEY, g TEXT, n INT, at TIMESTAMPTZ)";
const CREATE_EVENT_ROLLUP: &str =
    "CREATE ROLLUP r ON ev USING time_bucket('1 day', at) GROUP BY g AGGREGATES SUM(n) AS total";

fn daily_totals(table: &str) -> String {
    format!(
        "SELECT g, SUM(n) AS total FROM {table} GROUP BY time_bucket('1 day', at), g ORDER BY g"
    )
}

/// Refs #2816
#[test]
fn should_forget_a_rollup_with_its_table_after_a_restart() {
    // Arrange
    let directory = stored(
        "rollup-dropped-table",
        &[
            CREATE_EVENTS,
            "INSERT INTO ev VALUES (1, 'a', 10, '2026-01-01 01:00+00')",
            CREATE_EVENT_ROLLUP,
            "DROP TABLE ev",
            CREATE_EVENTS,
            "INSERT INTO ev VALUES (1, 'a', 100, '2026-01-01 01:00+00')",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let rollups = server.rows("SELECT rollup_name FROM pg_catalog.pg_rollups");
    let totals = server.rows(&daily_totals("ev"));
    let output =
        server
            .cassie
            .execute_sql(&server.session, "SELECT * FROM __cassie_rollup_r", vec![]);

    // Assert
    assert!(rollups.is_empty(), "{rollups:?}");
    assert_eq!(totals, [[text("a"), Value::Int64(100)]]);
    assert!(
        output.is_err(),
        "the output table must go with the source table"
    );
}

/// Refs #2816
#[test]
fn should_keep_a_rollup_on_its_renamed_table_after_a_restart() {
    // Arrange
    let directory = stored(
        "rollup-renamed-table",
        &[
            CREATE_EVENTS,
            "INSERT INTO ev VALUES (1, 'a', 10, '2026-01-01 01:00+00')",
            CREATE_EVENT_ROLLUP,
            "ALTER TABLE ev RENAME TO ev2",
        ],
    );

    // Act
    let server = Server::open(&directory);
    let source = server
        .cassie
        .catalog
        .get_rollup("r")
        .map(|rollup| rollup.source_collection);
    server.rows("INSERT INTO ev2 VALUES (2, 'a', 5, '2026-01-01 02:00+00')");
    server.rows("REFRESH ROLLUP r");
    let totals = server.rows(&daily_totals("ev2"));
    let state = server.rows("SELECT state FROM pg_catalog.pg_rollups");

    // Assert
    assert_eq!(source.as_deref(), Some("postgres.public.ev2"));
    assert_eq!(totals, [[text("a"), Value::Int64(15)]]);
    assert_eq!(state, [[text("ready")]]);
}

/// An earlier version kept the record of a rollup whose table was dropped.
///
/// Refs #2816
#[test]
fn should_remove_a_stored_rollup_without_a_table_at_startup() {
    // Arrange
    let directory = stored(
        "rollup-orphan-record",
        &[CREATE_EVENTS, CREATE_EVENT_ROLLUP],
    );
    {
        let server = Server::open(&directory);
        let rollups = server.cassie.midge.list_rollups().expect("stored rollups");
        server.rows("DROP TABLE ev");
        for rollup in rollups {
            server.cassie.midge.put_rollup(&rollup).expect("old record");
        }
    }

    // Act
    let server = Server::open(&directory);
    let known = server.rows("SELECT rollup_name FROM pg_catalog.pg_rollups");
    let stored = server.cassie.midge.list_rollups().expect("stored rollups");

    // Assert
    assert!(known.is_empty(), "{known:?}");
    assert!(stored.is_empty(), "{stored:?}");
}

/// An earlier version kept the rollup of a dropped table, and a new table with
/// the name took it over. Its output is then older than the table.
///
/// Refs #2816
#[test]
fn should_not_answer_from_a_rollup_older_than_its_table_after_a_restart() {
    // Arrange
    let directory = stored(
        "rollup-older-output",
        &[
            "CREATE TABLE earlier_output (id INT PRIMARY KEY)",
            CREATE_EVENTS,
            "INSERT INTO ev VALUES (1, 'a', 10, '2026-01-01 01:00+00')",
            CREATE_EVENT_ROLLUP,
        ],
    );
    {
        let server = Server::open(&directory);
        let rollups = server.cassie.midge.list_rollups().expect("stored rollups");
        server.rows("DROP TABLE ev");
        server.rows(CREATE_EVENTS);
        server.rows("INSERT INTO ev VALUES (1, 'a', 100, '2026-01-01 01:00+00')");
        for mut rollup in rollups {
            rollup.output_collection = "postgres.public.earlier_output".to_owned();
            server.cassie.midge.put_rollup(&rollup).expect("old record");
        }
    }

    // Act
    let server = Server::open(&directory);
    let state = server.rows("SELECT state FROM pg_catalog.pg_rollups");
    let totals = server.rows(&daily_totals("ev"));

    // Assert
    assert_eq!(state, [[text("stale")]]);
    assert_eq!(totals, [[text("a"), Value::Int64(100)]]);
}
