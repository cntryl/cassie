//! Open issues about materialized views: each test shows the right answers.

use crate::support_sql_script::{sql, Database};
use cassie::types::Value;

/// Refs #2395.
#[test]
fn should_store_json_values_as_json_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "INSERT INTO g VALUES (1)",
        "CREATE MATERIALIZED VIEW m AS SELECT jsonb_build_object('a', x) AS doc FROM g",
        "CREATE TABLE js (d JSONB)",
        r#"INSERT INTO js VALUES ('{"a": 1}')"#,
        "CREATE MATERIALIZED VIEW m2 AS SELECT d -> 'a' AS e FROM js",
    ]);
    let script = [
        sql("SELECT jsonb_typeof(doc), doc FROM m").returns(&[r#"object|{"a": 1}"#]),
        sql("SELECT jsonb_typeof(e), e FROM m2").returns(&["number|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2400.
#[test]
fn should_find_a_table_through_the_search_path_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "CREATE SCHEMA s2",
        "CREATE TABLE s2.kk (x INT)",
        "INSERT INTO g VALUES (1), (2)",
        "INSERT INTO s2.kk VALUES (2)",
        "SET search_path = s2, public",
    ]);
    let script = [
        sql("CREATE MATERIALIZED VIEW m2 AS SELECT g.x FROM g WHERE g.x IN (SELECT x FROM kk)")
            .completes("SELECT 1"),
        sql("SELECT x FROM m2").returns(&["2"]),
        sql("SET search_path = public").completes("SET"),
        sql("CREATE TABLE kk (x INT)").completes("CREATE TABLE"),
        sql("INSERT INTO kk VALUES (1)").completes("INSERT 0 1"),
        sql("REFRESH MATERIALIZED VIEW s2.m2").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT x FROM s2.m2").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2401.
#[test]
fn should_keep_the_schema_of_a_qualified_view_source_after_search_path_changes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE app.src (k INT)",
        "INSERT INTO app.src VALUES (1)",
        "SET search_path = app, public",
        "CREATE MATERIALIZED VIEW public.kept AS SELECT src.* FROM src",
        "CREATE TABLE public.src (k INT)",
        "INSERT INTO public.src VALUES (2)",
        "SET search_path = public",
        "ALTER TABLE app.src ADD COLUMN extra TEXT",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW kept").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM kept").names(&["k"]).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2401.
#[test]
fn should_refresh_a_materialized_view_over_star_after_a_new_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ba (a INT)",
        "INSERT INTO ba VALUES (1)",
        "CREATE MATERIALIZED VIEW mba AS SELECT * FROM ba",
        "ALTER TABLE ba ADD COLUMN b INT",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW mba").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM mba").returns(&["1"]),
        sql("ALTER TABLE ba DROP COLUMN a").fails("2BP01"),
        sql("ALTER TABLE ba DROP COLUMN b").completes("ALTER TABLE"),
        sql("ALTER TABLE ba DROP COLUMN a CASCADE").completes("ALTER TABLE"),
        sql("SELECT * FROM mba").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_group_a_materialized_view_by_the_type_of_each_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE k (id INT PRIMARY KEY, a TEXT, c CHAR(4))",
        "INSERT INTO k VALUES (1, 'x ', 'q'), (2, 'x', 'q')",
        "CREATE MATERIALIZED VIEW kv AS SELECT * FROM k",
    ]);
    let statement = sql("SELECT a || '|' AS a, count(*) FROM kv GROUP BY kv.a ORDER BY 1")
        .returns(&["x ||1", "x||1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_keep_the_declared_column_types_across_projection_refresh() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (id INT PRIMARY KEY, t TEXT, j JSONB)",
        "INSERT INTO g VALUES (1, '10', '1'), (2, '9', '2')",
        "CREATE MATERIALIZED PROJECTION p AS SELECT id, t, j FROM g",
    ]);
    let query = || {
        sql("SELECT id, t, row_number() OVER (ORDER BY t) FROM p ORDER BY id")
            .returns(&["1|10|1", "2|9|2"])
    };
    let script = [
        query(),
        sql("REFRESH MATERIALIZED PROJECTION p").succeeds(),
        query(),
        sql("SELECT id, count(*) FROM p GROUP BY id ORDER BY id").returns(&["1|1", "2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_keep_each_materialized_column_type_across_operators_refresh() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT PRIMARY KEY, n INT, t TEXT, c CHAR(2), d DATE, \
         ts TIMESTAMP, amount NUMERIC(6,2), doc JSONB)",
        "INSERT INTO source VALUES (1, 2, '10', 'a', '2024-01-02', \
         '2024-01-02 03:04:05', 1.50, '{\"a\":1}'), (2, 10, '2', 'a', \
         '2024-01-01', '2024-01-01 03:04:05', 2.50, '{\"a\":2}')",
        "CREATE MATERIALIZED VIEW typed_rows AS SELECT * FROM source",
    ]);
    let script = [
        sql("SELECT n FROM typed_rows ORDER BY n").returns(&["2", "10"]),
        sql("SELECT t FROM typed_rows ORDER BY t").returns(&["10", "2"]),
        sql(
            "SELECT min(n) = 2, max(n) = 10, min(t) = '10', max(t) = '2', \
           min(d) = DATE '2024-01-01', max(d) = DATE '2024-01-02', \
           min(ts) = TIMESTAMP '2024-01-01 03:04:05', \
           max(ts) = TIMESTAMP '2024-01-02 03:04:05', min(amount) = 1.50, \
           max(amount) = 2.50, min(id) = 1, max(id) = 2, min(c) = 'a', max(c) = 'a' \
           FROM typed_rows",
        )
        .returns(&["t|t|t|t|t|t|t|t|t|t|t|t|t|t"]),
        sql("SELECT count(DISTINCT id), count(DISTINCT c), count(DISTINCT doc) FROM typed_rows")
            .returns(&["2|1|2"]),
        sql(
            "SELECT count(DISTINCT n), count(DISTINCT t), count(DISTINCT c), \
           count(DISTINCT d), count(DISTINCT ts), count(DISTINCT amount), \
           count(DISTINCT doc), count(DISTINCT id) FROM typed_rows",
        )
        .returns(&["2|2|1|2|2|2|2|2"]),
        sql("SELECT n, count(*) FROM typed_rows GROUP BY n ORDER BY n").returns(&["2|1", "10|1"]),
        sql("SELECT id, count(*) FROM typed_rows GROUP BY id ORDER BY id").returns(&["1|1", "2|1"]),
        sql("SELECT t, count(*) FROM typed_rows GROUP BY t ORDER BY t").returns(&["10|1", "2|1"]),
        sql("SELECT c, count(*) FROM typed_rows GROUP BY c ORDER BY c").returns(&["a |2"]),
        sql("SELECT d, count(*) FROM typed_rows GROUP BY d ORDER BY d")
            .returns(&["2024-01-01|1", "2024-01-02|1"]),
        sql("SELECT ts, count(*) FROM typed_rows GROUP BY ts ORDER BY ts")
            .returns(&["2024-01-01 03:04:05|1", "2024-01-02 03:04:05|1"]),
        sql("SELECT amount, count(*) FROM typed_rows GROUP BY amount ORDER BY amount")
            .returns(&["1.50|1", "2.50|1"]),
        sql("SELECT doc, count(*) FROM typed_rows GROUP BY doc ORDER BY doc")
            .returns(&["{\"a\": 1}|1", "{\"a\": 2}|1"]),
        sql("SELECT t, row_number() OVER (ORDER BY t) FROM typed_rows ORDER BY t")
            .returns(&["10|1", "2|2"]),
        sql(
            "SELECT row_number() OVER (ORDER BY n), row_number() OVER (ORDER BY t), \
           row_number() OVER (ORDER BY d), row_number() OVER (ORDER BY ts), \
           row_number() OVER (ORDER BY amount), row_number() OVER (ORDER BY id), \
           row_number() OVER (ORDER BY c, id), row_number() OVER (ORDER BY doc) \
           FROM typed_rows ORDER BY id",
        )
        .returns(&["1|1|2|2|1|1|1|1", "2|2|1|1|2|2|2|2"]),
        sql("SELECT id, doc->>'a' FROM typed_rows ORDER BY id").returns(&["1|1", "2|2"]),
        sql("UPDATE source SET n = 3, t = '1', amount = 3.50, doc = '{\"a\":3}' WHERE id = 1")
            .completes("UPDATE 1"),
        sql("REFRESH MATERIALIZED VIEW typed_rows").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT n, t, amount, doc->>'a' FROM typed_rows WHERE id = 1").returns(&["3|1|3.50|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502.
#[test]
fn should_sort_a_materialized_view_by_the_type_of_each_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (id INT PRIMARY KEY, t TEXT, j JSONB)",
        "INSERT INTO g VALUES (1, '10', '1'), (2, '9', '2')",
        "CREATE MATERIALIZED VIEW gv AS SELECT * FROM g",
        "CREATE TABLE r (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO r VALUES (1, '{"a":1}')"#,
        "CREATE MATERIALIZED VIEW rv AS SELECT id, j FROM r",
    ]);
    let script = [
        sql("SELECT t FROM gv ORDER BY t").returns(&["10", "9"]),
        sql("SELECT max(t), min(t) FROM gv").returns(&["9|10"]),
        sql("SELECT id FROM rv ORDER BY id").returns(&["1"]),
        sql("SELECT max(id) FROM rv").returns(&["1"]),
        sql("SELECT DISTINCT id FROM rv").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502 and #2503.
#[test]
fn should_distinguish_json_documents_from_sql_null_after_refresh() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id INT PRIMARY KEY, j JSON, b JSONB)",
        "INSERT INTO n VALUES (1, NULL, NULL), (2, 'null', 'null'), (3, '\"null\"', '\"null\"')",
        "CREATE MATERIALIZED VIEW v AS SELECT id, j, b FROM n",
    ]);
    let query = || {
        sql("SELECT id, j IS NULL, b IS NULL, json_typeof(j), jsonb_typeof(b) FROM v ORDER BY id")
            .returns(&["1|t|t|NULL|NULL", "2|f|f|null|null", "3|f|f|string|string"])
    };
    let script = [
        query(),
        sql("REFRESH MATERIALIZED VIEW v").succeeds(),
        query(),
        sql("SELECT count(j), count(b), count(*) FROM v").returns(&["2|2|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2503.
#[test]
fn should_keep_sql_null_of_a_json_column_in_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n1 (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO n1 VALUES (1, '{"a":1}'), (2, NULL)"#,
        "CREATE MATERIALIZED VIEW n1v AS SELECT id, j FROM n1",
    ]);
    let script = [
        sql("SELECT id, j IS NULL FROM n1v ORDER BY id").returns(&["1|f", "2|t"]),
        sql("SELECT count(j), count(*) FROM n1v").returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2502 and #2503.
type SnapshotRows = Vec<Vec<Value>>;

struct MaterializedViewSnapshot {
    rows: SnapshotRows,
    counts: SnapshotRows,
    type_checks: SnapshotRows,
    distinct_counts: SnapshotRows,
    window_order: SnapshotRows,
}

struct ProjectionSnapshot {
    rows: SnapshotRows,
    counts: SnapshotRows,
    type_checks: SnapshotRows,
    distinct_counts: SnapshotRows,
    window_order: SnapshotRows,
    sort_order: SnapshotRows,
    grouped_counts: [(&'static str, SnapshotRows); 8],
    distinct_type_counts: SnapshotRows,
}

fn materialized_rows(
    cassie: &cassie::app::Cassie,
    session: &cassie::app::CassieSession,
    query: &str,
    purpose: &str,
) -> SnapshotRows {
    cassie
        .execute_sql(session, query, vec![])
        .unwrap_or_else(|error| panic!("{purpose}: {error}"))
        .rows()
        .to_vec()
}

fn read_materialized_view_snapshot(
    cassie: &cassie::app::Cassie,
    session: &cassie::app::CassieSession,
) -> MaterializedViewSnapshot {
    MaterializedViewSnapshot {
        rows: materialized_rows(
            cassie,
            session,
            "SELECT id, doc IS NULL, COALESCE(doc = 'null'::jsonb, false), j IS NULL, \
             COALESCE(json_typeof(j) = 'null', false) FROM null_view ORDER BY id",
            "read JSON null distinctions after restart",
        ),
        counts: materialized_rows(
            cassie,
            session,
            "SELECT count(doc), count(j), count(*) FROM null_view",
            "count JSON and JSONB values after restart",
        ),
        type_checks: materialized_rows(
            cassie,
            session,
            "SELECT min(n) = 2, max(n) = 10, min(t) = '10', max(t) = '2', \
             min(c) = 'a', max(c) = 'b', min(d) = DATE '2024-01-01', \
             max(d) = DATE '2024-01-02', min(ts) = TIMESTAMP '2024-01-01 03:04:05', \
             max(ts) = TIMESTAMP '2024-01-02 03:04:05', min(amount) = 1.50, \
             max(amount) = 2.50, min(id) = 1, max(id) = 2 FROM null_view",
            "read materialized column type operators after restart",
        ),
        distinct_counts: materialized_rows(
            cassie,
            session,
            "SELECT count(DISTINCT c), count(DISTINCT doc), count(DISTINCT id) FROM null_view",
            "read distinct materialized values after restart",
        ),
        window_order: materialized_rows(
            cassie,
            session,
            "SELECT row_number() OVER (ORDER BY n), row_number() OVER (ORDER BY t), \
             row_number() OVER (ORDER BY d), row_number() OVER (ORDER BY ts), \
             row_number() OVER (ORDER BY amount), row_number() OVER (ORDER BY id), \
             row_number() OVER (ORDER BY c, id), row_number() OVER (ORDER BY doc) \
             FROM null_view ORDER BY id",
            "read materialized window ordering after restart",
        ),
    }
}

fn read_projection_snapshot(
    cassie: &cassie::app::Cassie,
    session: &cassie::app::CassieSession,
) -> ProjectionSnapshot {
    // JSON has no PostgreSQL equality operator, so `j` is not groupable;
    // JSONB `doc` remains part of the supported grouping matrix.
    let grouped_counts = ["id", "n", "t", "c", "d", "ts", "amount", "doc"].map(|column| {
        let query =
            format!("SELECT count(*) FROM null_projection GROUP BY {column} ORDER BY {column}");
        (
            column,
            materialized_rows(
                cassie,
                session,
                &query,
                "group projection rows by a typed field after restart",
            ),
        )
    });
    ProjectionSnapshot {
        rows: materialized_rows(
            cassie,
            session,
            "SELECT id, doc IS NULL, COALESCE(doc = 'null'::jsonb, false), j IS NULL, \
             COALESCE(json_typeof(j) = 'null', false) FROM null_projection ORDER BY id",
            "read JSON null distinctions from projection after restart",
        ),
        counts: materialized_rows(
            cassie,
            session,
            "SELECT count(doc), count(j), count(*) FROM null_projection",
            "count JSON and JSONB projection values after restart",
        ),
        type_checks: materialized_rows(
            cassie,
            session,
            "SELECT min(n) = 2, max(n) = 10, min(t) = '10', max(t) = '2', \
             min(c) = 'a', max(c) = 'b', min(d) = DATE '2024-01-01', \
             max(d) = DATE '2024-01-02', min(ts) = TIMESTAMP '2024-01-01 03:04:05', \
             max(ts) = TIMESTAMP '2024-01-02 03:04:05', min(amount) = 1.50, \
             max(amount) = 2.50, min(id) = 1, max(id) = 2 FROM null_projection",
            "read projection type operators after restart",
        ),
        distinct_counts: materialized_rows(
            cassie,
            session,
            "SELECT count(DISTINCT c), count(DISTINCT doc), count(DISTINCT id) \
             FROM null_projection",
            "read distinct projection values after restart",
        ),
        window_order: materialized_rows(
            cassie,
            session,
            "SELECT row_number() OVER (ORDER BY n), row_number() OVER (ORDER BY t), \
             row_number() OVER (ORDER BY d), row_number() OVER (ORDER BY ts), \
             row_number() OVER (ORDER BY amount), row_number() OVER (ORDER BY id), \
             row_number() OVER (ORDER BY c, id), row_number() OVER (ORDER BY doc) \
             FROM null_projection ORDER BY id",
            "read projection window ordering after restart",
        ),
        sort_order: materialized_rows(
            cassie,
            session,
            "SELECT row_number() OVER (ORDER BY id), row_number() OVER (ORDER BY n), \
             row_number() OVER (ORDER BY t), row_number() OVER (ORDER BY c, id), \
             row_number() OVER (ORDER BY d), row_number() OVER (ORDER BY ts), \
             row_number() OVER (ORDER BY amount), row_number() OVER (ORDER BY doc) \
             FROM null_projection ORDER BY id",
            "read projection sort type ordering after restart",
        ),
        grouped_counts,
        distinct_type_counts: materialized_rows(
            cassie,
            session,
            "SELECT count(DISTINCT n), count(DISTINCT t), count(DISTINCT c), \
             count(DISTINCT d), count(DISTINCT ts), count(DISTINCT amount), \
             count(DISTINCT doc), count(DISTINCT id) FROM null_projection",
            "read projection distinct type matrix after restart",
        ),
    }
}

fn assert_null_snapshots(view: &MaterializedViewSnapshot, projection: &ProjectionSnapshot) {
    assert_eq!(
        view.rows,
        [
            [
                Value::Int64(1),
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(false),
                Value::Bool(true),
            ],
            [
                Value::Int64(2),
                Value::Bool(true),
                Value::Bool(false),
                Value::Bool(true),
                Value::Bool(false),
            ],
        ]
    );
    assert_eq!(projection.rows, view.rows);
    assert_eq!(
        view.counts,
        [[Value::Int64(1), Value::Int64(1), Value::Int64(2)]]
    );
    assert_eq!(projection.counts, view.counts);
}

fn assert_materialized_type_operations(
    view: &MaterializedViewSnapshot,
    projection: &ProjectionSnapshot,
) {
    let all_true = vec![vec![Value::Bool(true); 14]];
    assert_eq!(view.type_checks, all_true);
    assert_eq!(projection.type_checks, view.type_checks);
    assert_eq!(
        view.distinct_counts,
        [[Value::Int64(2), Value::Int64(1), Value::Int64(2)]]
    );
    assert_eq!(projection.distinct_counts, view.distinct_counts);
    assert_eq!(
        view.window_order,
        [
            [
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(1),
            ],
            [
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(2),
            ],
        ]
    );
    assert_eq!(projection.window_order, view.window_order);
}

fn assert_projection_type_matrix(projection: &ProjectionSnapshot) {
    assert_eq!(
        projection.sort_order,
        [
            [
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(1),
                Value::Int64(1),
            ],
            [
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(2),
                Value::Int64(2),
            ],
        ]
    );
    let one_per_value = vec![vec![Value::Int64(1)], vec![Value::Int64(1)]];
    for (column, groups) in &projection.grouped_counts {
        assert_eq!(groups, &one_per_value, "GROUP BY {column}");
    }
    assert_eq!(
        projection.distinct_type_counts,
        [[
            Value::Int64(2),
            Value::Int64(2),
            Value::Int64(2),
            Value::Int64(2),
            Value::Int64(2),
            Value::Int64(2),
            Value::Int64(1),
            Value::Int64(2),
        ]]
    );
}

/// Refs #2502 and #2503.
#[test]
fn should_preserve_sql_json_null_after_materialized_refresh_restart() {
    // Arrange
    let path = crate::support_sql::data_dir("materialized-json-null-restart");
    let cassie = crate::support_sql::new_local_cassie(&path).expect("open local Cassie");
    cassie.startup().expect("start local Cassie");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE null_source (id INT PRIMARY KEY, n INT, t TEXT, c CHAR(2), d DATE, \
         ts TIMESTAMP, amount NUMERIC(6,2), doc JSONB, j JSON)",
        "INSERT INTO null_source VALUES (1, 2, '10', 'a', '2024-01-02', \
         '2024-01-02 03:04:05', 1.50, NULL, NULL), (2, 10, '2', 'b', '2024-01-01', \
         '2024-01-01 03:04:05', 2.50, 'null'::jsonb, 'null'::json)",
        "CREATE MATERIALIZED VIEW null_view AS SELECT * FROM null_source",
        "CREATE MATERIALIZED PROJECTION null_projection AS SELECT * FROM null_source",
        "UPDATE null_source SET doc = 'null'::jsonb, j = 'null'::json WHERE id = 1",
        "UPDATE null_source SET doc = NULL, j = NULL WHERE id = 2",
        "REFRESH MATERIALIZED VIEW null_view",
        "REFRESH MATERIALIZED PROJECTION null_projection",
    ] {
        cassie
            .execute_sql(&session, statement, vec![])
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    drop(session);
    drop(cassie);

    // Act
    let restarted = crate::support_sql::new_local_cassie(&path).expect("reopen local Cassie");
    restarted.startup().expect("recover materialized view");
    let session = restarted.create_session("tester", None);
    let view = read_materialized_view_snapshot(&restarted, &session);
    let projection = read_projection_snapshot(&restarted, &session);

    // Assert
    assert_null_snapshots(&view, &projection);
    assert_materialized_type_operations(&view, &projection);
    assert_projection_type_matrix(&projection);
    drop(session);
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2508.
#[test]
fn should_keep_a_materialized_view_bound_to_a_renamed_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 1)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
        "ALTER TABLE src RENAME COLUMN v TO w",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("ALTER TABLE src ADD COLUMN v TEXT DEFAULT 'secret'").completes("ALTER TABLE"),
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM mv").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_keep_a_materialized_view_bound_to_a_renamed_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 1)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
        "ALTER TABLE src RENAME TO src_live",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    ]);
    let script = [
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT * FROM mv").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_refuse_to_drop_what_a_materialized_view_uses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
    ]);
    let script = [
        sql("ALTER TABLE src DROP COLUMN v").fails("2BP01"),
        sql("DROP TABLE src").fails("2BP01"),
        sql("DROP TABLE src CASCADE").completes("DROP TABLE"),
        sql("SELECT * FROM mv").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_follow_a_renamed_column_in_a_materialized_scalar_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (k INT)",
        "INSERT INTO t VALUES (7)",
        "CREATE MATERIALIZED VIEW mv AS SELECT (SELECT t.k FROM t LIMIT 1) AS a",
    ]);
    let script = [
        sql("ALTER TABLE t RENAME COLUMN k TO moved").completes("ALTER TABLE"),
        sql("ALTER TABLE t ADD COLUMN k INT DEFAULT 99").completes("ALTER TABLE"),
        sql("REFRESH MATERIALIZED VIEW mv").completes("REFRESH MATERIALIZED VIEW"),
        sql("SELECT a FROM mv").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508.
#[test]
fn should_drop_a_materialized_view_reached_through_a_plain_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (k INT)",
        "CREATE VIEW v AS SELECT k FROM t",
        "CREATE MATERIALIZED VIEW mv AS SELECT k FROM v",
        "CREATE TABLE spare (k INT)",
        "INSERT INTO spare VALUES (42)",
        "CREATE VIEW keep AS SELECT k FROM spare",
    ]);
    let script = [
        sql("DROP VIEW v").fails("2BP01"),
        sql("DROP TABLE t CASCADE").completes("DROP TABLE"),
        sql("SELECT * FROM v").fails("42P01"),
        sql("SELECT * FROM mv").fails("42P01"),
        sql("SELECT * FROM keep").returns(&["42"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2613.
#[test]
fn should_keep_columns_apart_that_differ_only_in_case() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE q ("Num" INT, num INT)"#,
        "INSERT INTO q VALUES (1, 3)",
    ]);
    let script = [
        sql("CREATE MATERIALIZED VIEW m AS SELECT * FROM q").completes("SELECT 1"),
        sql("SELECT * FROM m")
            .names(&["Num", "num"])
            .types(&[23, 23])
            .returns(&["1|3"]),
        sql(r#"CREATE MATERIALIZED VIEW m2 AS SELECT "Num", num FROM q"#).completes("SELECT 1"),
        sql(r#"SELECT num, "Num" FROM m2"#).returns(&["3|1"]),
        sql(r#"CREATE MATERIALIZED VIEW m3 ("Num", num) AS SELECT num, "Num" FROM q"#)
            .completes("SELECT 1"),
        sql("REFRESH MATERIALIZED VIEW m3").completes("REFRESH MATERIALIZED VIEW"),
        sql(r#"SELECT "Num", num FROM m3"#).returns(&["3|1"]),
        sql(r#"CREATE MATERIALIZED VIEW bad AS SELECT "Num", "Num" FROM q"#).fails("42701"),
        sql("CREATE MATERIALIZED VIEW bad (NUM, num) AS SELECT * FROM q").fails("42701"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2613.
#[test]
fn should_keep_columns_apart_in_a_with_query_with_a_short_column_list() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT)"#,
        "INSERT INTO qc VALUES ('x', 1, 3)",
    ]);
    let script = [
        sql(r#"WITH p(c0) AS (SELECT * FROM qc) SELECT "Num" FROM p"#).returns(&["1"]),
        sql("WITH p(c0) AS (SELECT * FROM qc) SELECT num, c0 FROM p").returns(&["3|x"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2400. `EXISTS`, a scalar subquery and a `WITH` query, in materialized and in
/// plain views.
#[test]
fn should_bind_every_kind_of_subquery_of_a_view_when_it_is_created() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT)",
        "CREATE SCHEMA s2",
        "CREATE TABLE s2.kk (x INT)",
        "INSERT INTO g VALUES (1), (2)",
        "INSERT INTO s2.kk VALUES (2)",
        "SET search_path = s2, public",
    ]);
    let views = [
        (
            "by_exists",
            "SELECT g.x FROM g WHERE EXISTS (SELECT 1 FROM kk WHERE kk.x = g.x)",
        ),
        ("by_scalar", "SELECT (SELECT max(x) FROM kk) AS x"),
        ("by_with", "WITH w AS (SELECT x FROM kk) SELECT x FROM w"),
    ];
    let mut script = Vec::new();
    for (name, query) in views {
        script.push(
            sql(&format!(
                "CREATE MATERIALIZED VIEW public.m_{name} AS {query}"
            ))
            .completes("SELECT 1"),
        );
        script.push(sql(&format!("CREATE VIEW public.p_{name} AS {query}")).succeeds());
    }
    script.push(sql("SET search_path = public").completes("SET"));
    for (name, _) in views {
        script.push(
            sql(&format!("REFRESH MATERIALIZED VIEW m_{name}"))
                .completes("REFRESH MATERIALIZED VIEW"),
        );
        script.push(sql(&format!("SELECT x FROM m_{name}")).returns(&["2"]));
        script.push(sql(&format!("SELECT x FROM p_{name}")).returns(&["2"]));
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2395. Expected types are `PostgreSQL` 19's.
#[test]
fn should_store_calculated_json_values_as_json_after_a_refresh() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE js (d JSON, b JSONB)",
        r#"INSERT INTO js VALUES ('{"a": 1}', '{"a": [1, 2]}')"#,
    ]);
    let query = || {
        sql("SELECT json_typeof(e), jsonb_typeof(f), jsonb_typeof(w) FROM m")
            .returns(&["number|array|object"])
    };
    let script = [
        sql(
            "CREATE MATERIALIZED VIEW m AS SELECT d -> 'a' AS e, b -> 'a' AS f, \
             to_jsonb(js) AS w FROM js",
        )
        .completes("SELECT 1"),
        query(),
        sql("REFRESH MATERIALIZED VIEW m").completes("REFRESH MATERIALIZED VIEW"),
        query(),
        sql("SELECT f FROM m").types(&[3802]).returns(&["[1, 2]"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2395. Other calculated types are stored as `CREATE TABLE AS` stores them.
#[test]
fn should_store_calculated_values_in_a_materialized_view_as_in_a_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE g (x INT)", "INSERT INTO g VALUES (1)"]);
    let query = "SELECT ARRAY[x, 2] AS arr, DATE '2026-01-01' + x AS dt, x * 1.50 AS n, \
                 decode('01ff', 'hex') AS by FROM g";
    let stored = |relation: &str| {
        sql(&format!("SELECT arr, dt, n, by FROM {relation}"))
            .types(&[1007, 1082, 1700, 17])
            .returns(&["{1,2}|2026-01-02|1.50|\\x01ff"])
    };
    let script = [
        sql(&format!("CREATE TABLE copied AS {query}")).succeeds(),
        sql(&format!("CREATE MATERIALIZED VIEW viewed AS {query}")).completes("SELECT 1"),
        stored("copied"),
        stored("viewed"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2508. The old table of a swap cannot be dropped while the view reads it.
#[test]
fn should_refuse_to_drop_a_renamed_table_that_a_materialized_view_reads() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, v FROM src",
        "ALTER TABLE src RENAME TO src_old",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    ]);
    let script = [
        sql("DROP TABLE src_old").fails("2BP01"),
        sql("DROP TABLE src").completes("DROP TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2613. A full or partial column list of a `WITH` query as the source of a write.
#[test]
fn should_write_from_a_with_query_over_columns_that_differ_only_in_case() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE qc ("My Col" TEXT, "Num" INT, num INT)"#,
        "INSERT INTO qc VALUES ('x', 1, 3)",
        "CREATE TABLE target (a TEXT, b INT, c INT)",
    ]);
    let script = [
        sql(r#"INSERT INTO target WITH p(c0) AS (SELECT * FROM qc) SELECT c0, "Num", num FROM p"#)
            .completes("INSERT 0 1"),
        sql(
            "INSERT INTO target WITH p(c0, c1, c2) AS (SELECT * FROM qc) SELECT c0, c1, c2 \
             FROM p",
        )
        .completes("INSERT 0 1"),
        sql("SELECT a, b, c FROM target").returns(&["x|1|3", "x|1|3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
