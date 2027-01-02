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

/// A rollup of `ev` and a rollup of its output.
const ROLLUP_CHAIN: [&str; 4] = [
    CREATE_EVENTS,
    "INSERT INTO ev VALUES (1, 'a', 10, '2026-01-01 01:00+00')",
    "CREATE ROLLUP a ON ev USING time_bucket('1 day', at) GROUP BY g AGGREGATES SUM(n) AS total, \
     MAX(at) AS latest",
    "CREATE ROLLUP b ON __cassie_rollup_a USING time_bucket('1 day', latest) GROUP BY g \
     AGGREGATES MAX(total) AS most",
];
const CHAIN_QUERY: &str = "SELECT g, MAX(total) AS most FROM __cassie_rollup_a \
     GROUP BY time_bucket('1 day', latest), g ORDER BY g";
const ROLLUP_STATES: &str =
    "SELECT rollup_name, state FROM pg_catalog.pg_rollups ORDER BY rollup_name";

fn rollup_states(server: &Server) -> Vec<(String, String)> {
    let local = |value: &Value| {
        let name = value.as_str().expect("text");
        name.rsplit('.').next().unwrap_or(name).to_owned()
    };
    server
        .rows(ROLLUP_STATES)
        .iter()
        .map(|row| (local(&row[0]), local(&row[1])))
        .collect()
}

fn states(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(name, state)| ((*name).to_owned(), (*state).to_owned()))
        .collect()
}

/// Refs #2816
#[test]
fn should_keep_a_rollup_of_an_output_that_a_refresh_replaces() {
    // Arrange
    let directory = stored("rollup-chain-refresh", &ROLLUP_CHAIN);
    let server = Server::open(&directory);
    server.rows("UPDATE ev SET n = 20 WHERE id = 1");

    // Act
    server.rows("REFRESH ROLLUP a");
    let after_source = rollup_states(&server);
    let read_from_source = server.rows(CHAIN_QUERY);
    server.rows("REFRESH ROLLUP b");
    let after_both = rollup_states(&server);
    drop(server);
    let server = Server::open(&directory);
    let after_restart = rollup_states(&server);
    let read_after_restart = server.rows(CHAIN_QUERY);

    // Assert
    assert_eq!(after_source, states(&[("a", "ready"), ("b", "stale")]));
    assert_eq!(read_from_source, [[text("a"), Value::Int64(20)]]);
    assert_eq!(after_both, states(&[("a", "ready"), ("b", "ready")]));
    assert_eq!(after_restart, after_both);
    assert_eq!(read_after_restart, read_from_source);
}

/// A server can stop when a refresh dropped the output and did not make it anew.
///
/// Refs #2816
#[test]
fn should_keep_a_rollup_whose_source_output_is_missing_at_startup() {
    // Arrange
    let directory = stored("rollup-chain-stop", &ROLLUP_CHAIN);
    {
        let server = Server::open(&directory);
        server
            .cassie
            .midge
            .drop_replaced_collection("__cassie_rollup_a")
            .expect("drop the output as a refresh does");
    }

    // Act
    let server = Server::open(&directory);
    let after_restart = rollup_states(&server);
    server.rows("REFRESH ROLLUP a");
    server.rows("REFRESH ROLLUP b");
    let read = server.rows(CHAIN_QUERY);

    // Assert
    assert_eq!(after_restart.len(), 2, "{after_restart:?}");
    assert_eq!(after_restart[1], ("b".to_owned(), "stale".to_owned()));
    assert_eq!(
        rollup_states(&server),
        states(&[("a", "ready"), ("b", "ready")])
    );
    assert_eq!(read, [[text("a"), Value::Int64(10)]]);
}

/// Refs #2816
#[test]
fn should_drop_every_rollup_built_on_a_dropped_table_or_rollup() {
    for drop_source in ["DROP TABLE ev", "DROP ROLLUP a"] {
        // Arrange
        let directory = stored("rollup-chain-drop", &ROLLUP_CHAIN);
        let server = Server::open(&directory);

        // Act
        server.rows(drop_source);
        let live = rollup_states(&server);
        let outputs = ["__cassie_rollup_a", "__cassie_rollup_b"]
            .map(|output| server.cassie.catalog.get_collection(output).is_some());
        drop(server);
        let restarted = rollup_states(&Server::open(&directory));

        // Assert
        assert!(live.is_empty(), "{drop_source}: {live:?}");
        assert_eq!(outputs, [false, false], "{drop_source}");
        assert!(restarted.is_empty(), "{drop_source}: {restarted:?}");
    }
}

/// Refs #2816
#[test]
fn should_restore_a_rollup_when_the_drop_of_its_table_is_rolled_back() {
    // Arrange
    let directory = stored("rollup-drop-rollback", &ROLLUP_CHAIN);
    let server = Server::open(&directory);
    // A refresh in this process replaces the output.
    server.rows("REFRESH ROLLUP a");
    server.rows("REFRESH ROLLUP b");

    // Act
    server.rows("BEGIN");
    server.rows("DROP TABLE ev");
    let dropped = rollup_states(&server);
    server.rows("ROLLBACK");
    let rolled_back = rollup_states(&server);
    let output = server.rows("SELECT g, total FROM __cassie_rollup_a");
    server.rows("BEGIN");
    server.rows("DROP TABLE ev");
    server.rows("COMMIT");
    let committed = rollup_states(&server);
    drop(server);
    let server = Server::open(&directory);
    let restarted = rollup_states(&server);
    let outputs = ["ev", "__cassie_rollup_a", "__cassie_rollup_b"]
        .map(|output| server.cassie.catalog.get_collection(output).is_some());

    // Assert
    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(rolled_back, states(&[("a", "ready"), ("b", "ready")]));
    assert_eq!(output, [[text("a"), Value::Int64(10)]]);
    assert!(committed.is_empty(), "{committed:?}");
    assert!(restarted.is_empty(), "{restarted:?}");
    assert_eq!(outputs, [false; 3]);
}

/// Refs #2816
#[test]
fn should_keep_a_rollup_of_a_projection_output_until_the_projection_is_dropped() {
    // Arrange
    let directory = stored(
        "rollup-projection-output",
        &[
            CREATE_EVENTS,
            "INSERT INTO ev VALUES (1, 'a', 10, '2026-01-01 01:00+00')",
            "CREATE MATERIALIZED PROJECTION mv AS SELECT id, g, n, at FROM ev",
        ],
    );
    let server = Server::open(&directory);
    let projection = server.cassie.catalog.get_materialized_projection("mv");
    let output = projection
        .and_then(|meta| meta.active_output_collection().map(str::to_owned))
        .expect("output of the projection");
    let output = output.rsplit('.').next().expect("local name");
    server.rows(&format!(
        "CREATE ROLLUP r ON {output} USING time_bucket('1 day', at) GROUP BY g AGGREGATES SUM(n) \
         AS total"
    ));
    server.rows("UPDATE ev SET n = 20 WHERE id = 1");

    // Act
    server.rows("REFRESH MATERIALIZED PROJECTION mv");
    let live = rollup_states(&server);
    let read = server.rows(&daily_totals(output));
    drop(server);
    let server = Server::open(&directory);
    let restarted = rollup_states(&server);
    let read_after_restart = server.rows(&daily_totals(output));
    server.rows("DROP MATERIALIZED PROJECTION mv");
    let dropped = rollup_states(&server);
    let rollup_output = server.cassie.catalog.get_collection("__cassie_rollup_r");

    // Assert
    assert_eq!(live, states(&[("r", "stale")]));
    assert_eq!(read, [[text("a"), Value::Int64(20)]]);
    assert_eq!(restarted, live);
    assert_eq!(read_after_restart, read);
    assert!(dropped.is_empty(), "{dropped:?}");
    assert!(rollup_output.is_none());
}

/// Refs #2816
#[test]
fn should_drop_a_schema_with_a_rollup_created_by_the_same_server() {
    // Arrange
    let directory = stored("rollup-schema-drop", &["CREATE SCHEMA app"]);
    let server = Server::open(&directory);
    for statement in ROLLUP_CHAIN {
        let statement = statement
            .replace("TABLE ev", "TABLE app.ev")
            .replace("INTO ev", "INTO app.ev")
            .replace("ROLLUP a ON ev", "ROLLUP app.a ON app.ev")
            .replace(
                "ROLLUP b ON __cassie_rollup_a",
                "ROLLUP app.b ON app.__cassie_rollup_a",
            );
        server.rows(&statement);
    }
    let created = rollup_states(&server);

    // Act
    server.rows("DROP SCHEMA app CASCADE");
    let live = rollup_states(&server);
    drop(server);
    let restarted = rollup_states(&Server::open(&directory));

    // Assert
    assert_eq!(created, states(&[("a", "ready"), ("b", "ready")]));
    assert!(live.is_empty(), "{live:?}");
    assert!(restarted.is_empty(), "{restarted:?}");
}
