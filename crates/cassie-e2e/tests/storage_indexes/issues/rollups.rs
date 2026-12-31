//! Open issues about rollups: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2445.
#[test]
fn should_answer_from_a_rollup_as_from_its_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id BIGINT PRIMARY KEY, at TIMESTAMP, g JSONB, w TEXT)",
        "INSERT INTO ev VALUES (1, '2026-01-01T00:10:00', '{\"a\":1}', 'x'), (2, \
         '2026-01-01T00:20:00', NULL, NULL), (3, '2026-01-01T01:20:00', '{\"a\":2}', 'y')",
        "CREATE ROLLUP r ON ev USING time_bucket('1 hour', at) GROUP BY g, w AGGREGATES \
         COUNT(*) AS total",
        "REFRESH ROLLUP r",
    ]);
    let script = [
        sql(
            "SELECT g IS NULL, g ? 'a', w IS NULL, COUNT(*) AS total FROM ev GROUP BY \
             time_bucket('1 hour', at), g, w ORDER BY g",
        )
        .returns(&["f|t|f|1", "f|t|f|1", "t|NULL|t|1"]),
        sql(
            "SELECT time_bucket('1 hour', at)::text, COUNT(*) AS total FROM ev GROUP BY \
             time_bucket('1 hour', at), g, w ORDER BY 1",
        )
        .returns(&[
            "2026-01-01 00:00:00|1",
            "2026-01-01 00:00:00|1",
            "2026-01-01 01:00:00|1",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2445.
#[test]
fn should_group_sql_null_separately_from_jsonb_null_in_a_rollup() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, at TIMESTAMP, g JSONB)",
        "INSERT INTO ev VALUES (1, '2026-01-01', NULL), (2, '2026-01-01', 'null'), \
         (3, '2026-01-01', '\"null\"')",
    ]);
    let query = || {
        sql(
            "SELECT g IS NULL, g::text AS doc, COUNT(*) FROM ev GROUP BY time_bucket('1 hour', at), g \
             ORDER BY g",
        )
        .returns(&["f|null|1", "f|\"null\"|1", "t|NULL|1"])
    };
    let script = [
        query(),
        sql(
            "CREATE ROLLUP r ON ev USING time_bucket('1 hour', at) GROUP BY g \
             AGGREGATES COUNT(*) AS total",
        )
        .succeeds(),
        query(),
        sql("REFRESH ROLLUP r").succeeds(),
        query(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2504.
#[test]
fn should_create_rollups_for_more_aggregates() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, g TEXT, i INT, n NUMERIC(10,2), re REAL, iv \
         INTERVAL, b BOOLEAN, at TIMESTAMPTZ)",
        "INSERT INTO a VALUES (1, 'a', 1, 1.5, 1.5, '1 day', true, '2024-01-01')",
    ]);
    let script = [
        sql(
            "CREATE ROLLUP r1 ON a USING time_bucket('1 day', at) GROUP BY g AGGREGATES AVG(i) \
             AS s",
        )
        .succeeds(),
        sql(
            "CREATE ROLLUP r2 ON a USING time_bucket('1 day', at) GROUP BY g AGGREGATES SUM(n) \
             AS s",
        )
        .succeeds(),
        sql(
            "CREATE ROLLUP r3 ON a USING time_bucket('1 day', at) GROUP BY g AGGREGATES AVG(n) \
             AS s",
        )
        .succeeds(),
        sql(
            "CREATE ROLLUP r4 ON a USING time_bucket('1 day', at) GROUP BY g AGGREGATES \
             SUM(re) AS s",
        )
        .succeeds(),
        sql(
            "CREATE ROLLUP r5 ON a USING time_bucket('1 day', at) GROUP BY g AGGREGATES \
             SUM(iv) AS s",
        )
        .succeeds(),
        sql(
            "CREATE ROLLUP r6 ON a USING time_bucket('1 day', at) GROUP BY g AGGREGATES \
             bool_and(b) AS s",
        )
        .succeeds(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2504.
#[test]
fn should_keep_exact_bigint_sums_in_the_rollup() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, at TIMESTAMP, g TEXT, n BIGINT)",
        "INSERT INTO ev VALUES (1, '2026-01-01', 'a', 9223372036854775807), \
         (2, '2026-01-01', 'a', 1)",
    ]);
    let script = [
        sql(
            "CREATE ROLLUP r ON ev USING time_bucket('1 day', at) GROUP BY g \
             AGGREGATES SUM(n) AS total",
        )
        .succeeds(),
        sql("SELECT total FROM __cassie_rollup_r").returns(&["9223372036854775808"]),
        sql("REFRESH ROLLUP r").succeeds(),
        sql("SELECT SUM(n) FROM ev GROUP BY time_bucket('1 day', at), g")
            .returns(&["9223372036854775808"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2504.
#[test]
fn should_refresh_a_rollup_after_a_type_change() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r2 (id INT PRIMARY KEY, g TEXT, n INT, at TIMESTAMPTZ)",
        "INSERT INTO r2 VALUES (1, 'a', 1, '2024-03-10 01:00+00')",
        "CREATE ROLLUP rr ON r2 USING time_bucket('1 day', at) GROUP BY g AGGREGATES SUM(n) AS \
         sn",
        "ALTER TABLE r2 ALTER COLUMN n TYPE NUMERIC(8,2)",
    ]);
    let script = [
        sql("REFRESH ROLLUP rr").succeeds(),
        sql("SELECT sn FROM __cassie_rollup_rr").returns(&["1.00"]),
        sql("SELECT g, SUM(n) AS sn FROM r2 GROUP BY time_bucket('1 day', at), g")
            .returns(&["a|1.00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2445. A NULL group key of each type that a rollup groups by stays NULL.
#[test]
fn should_keep_a_null_group_key_of_each_type_in_a_rollup() {
    // Arrange
    let columns = [
        ("i", "INT", "7"),
        ("b", "BOOLEAN", "true"),
        ("n", "NUMERIC(10,2)", "1.50"),
        ("f", "DOUBLE PRECISION", "1.5"),
        ("d", "DATE", "'2026-01-02'"),
        ("s", "TIMESTAMP", "'2026-01-02 03:00:00'"),
        ("u", "UUID", "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"),
    ];
    let mut database = Database::with(&[]);
    let mut script = Vec::new();
    for (name, data_type, value) in columns {
        let query = || {
            sql(&format!(
                "SELECT {name} IS NULL, count(*) AS total FROM t_{name} GROUP BY \
                 time_bucket('1 hour', at), {name} ORDER BY {name}"
            ))
            .returns(&["f|1", "t|1"])
        };
        script.extend([
            sql(&format!(
                "CREATE TABLE t_{name} (id INT PRIMARY KEY, at TIMESTAMP, {name} {data_type})"
            ))
            .succeeds(),
            sql(&format!(
                "INSERT INTO t_{name} VALUES (1, '2026-01-01', {value}), (2, '2026-01-01', NULL)"
            ))
            .completes("INSERT 0 2"),
            query(),
            sql(&format!(
                "CREATE ROLLUP r_{name} ON t_{name} USING time_bucket('1 hour', at) GROUP BY \
                 {name} AGGREGATES COUNT(*) AS total"
            ))
            .succeeds(),
            sql(&format!("REFRESH ROLLUP r_{name}")).succeeds(),
            query(),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2504. A fresh rollup answers with the rows and column types of its table.
#[test]
fn should_answer_each_aggregate_from_a_rollup_as_from_its_table() {
    // Arrange
    let aggregates = [
        "AVG(i)",
        "SUM(n)",
        "AVG(n)",
        "SUM(re)",
        "SUM(iv)",
        "SUM(i + 0.5)",
        "MIN(n)",
        "MAX(iv)",
        "MIN(re)",
        "MAX(at)",
        "bool_and(b)",
        "bool_or(b)",
    ];
    let fixture = crate::support_sql_fixture::sql_fixture(
        "rollup-aggregate-types",
        &[
            "CREATE TABLE a (id INT PRIMARY KEY, g TEXT, i INT, n NUMERIC(10,2), re REAL, iv \
             INTERVAL, b BOOLEAN, at TIMESTAMPTZ)",
            "INSERT INTO a VALUES (1, 'a', 1, 1.5, 1.5, '1 day', true, '2024-01-01'), (2, 'a', \
             2, 2.25, 2.25, '2 hours', false, '2024-01-01')",
        ],
    );

    // Act
    let mut differences = Vec::new();
    for (position, aggregate) in aggregates.iter().enumerate() {
        let query =
            format!("SELECT g, {aggregate} AS s FROM a GROUP BY time_bucket('1 day', at), g");
        let read = || {
            fixture
                .execute(&query)
                .map(|result| (result.columns().to_vec(), result.rows().to_vec()))
                .map_err(|error| error.to_string())
        };
        let table = read();
        let created = fixture.execute(&format!(
            "CREATE ROLLUP r{position} ON a USING time_bucket('1 day', at) GROUP BY g \
             AGGREGATES {aggregate} AS s"
        ));
        if let Err(error) = created {
            differences.push(format!("{aggregate}: {error}"));
            continue;
        }
        let rolled = read();
        if rolled != table || table.is_err() {
            differences.push(format!("{aggregate}: {rolled:?} instead of {table:?}"));
        }
        let _ = fixture.execute(&format!("DROP ROLLUP r{position}"));
    }

    // Assert
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

/// A daily rollup that is refreshed from the changed rows alone.
const NAMED_BY_CASE: [&str; 4] = [
    "CREATE TABLE sales (id INT PRIMARY KEY, \"At\" TIMESTAMP NOT NULL, at TIMESTAMP NOT NULL, \
     \"G\" TEXT NOT NULL, g TEXT NOT NULL, \"Amount\" INT, amount INT)",
    "CREATE INDEX sales_at ON sales USING time_series (at) WITH (bucket_width = '1 day', \
     partition_by = g)",
    "INSERT INTO sales VALUES (1, '2020-01-01', '2026-01-01', 'X', 'a', 100, 1)",
    "CREATE ROLLUP daily ON sales USING time_bucket('1 day', at) GROUP BY g AGGREGATES \
     COUNT(*) AS n, SUM(amount) AS total, MAX(amount) AS most",
];

/// Refs #2749. The other column of each pair differs only by case and is
/// declared first.
#[test]
fn should_total_the_named_column_when_names_differ_only_by_case() {
    // Arrange
    let mut database = Database::with(&NAMED_BY_CASE);
    let rollup = |rows: &[&str]| {
        sql("SELECT g, n, total, most FROM __cassie_rollup_daily ORDER BY g").returns(rows)
    };
    // A rollup does not answer aggregates inside of an expression.
    let source = |rows: &[&str]| {
        sql(
            "SELECT g, COUNT(*) + 0, SUM(amount) + 0, MAX(amount) + 0 FROM sales \
             GROUP BY time_bucket('1 day', at), g ORDER BY g",
        )
        .returns(rows)
    };
    let script = [
        rollup(&["a|1|1|1"]),
        sql("INSERT INTO sales VALUES (2, '2020-01-02', '2026-01-01', 'Y', 'a', 200, 2)")
            .succeeds(),
        rollup(&["a|2|3|2"]),
        source(&["a|2|3|2"]),
        sql("UPDATE sales SET amount = 7 WHERE id = 2").succeeds(),
        rollup(&["a|2|8|7"]),
        source(&["a|2|8|7"]),
        sql("UPDATE sales SET \"Amount\" = 9, \"G\" = 'Z' WHERE id = 2").succeeds(),
        rollup(&["a|2|8|7"]),
        sql("DELETE FROM sales WHERE id = 1").succeeds(),
        rollup(&["a|1|7|7"]),
        source(&["a|1|7|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2750. `SUM` of BIGINT is NUMERIC in PostgreSQL, and of the smaller
/// integers BIGINT.
#[test]
fn should_type_a_rollup_sum_as_its_table_does_after_a_type_change() {
    // Arrange
    let answers = |data_type: &str, oid: i32| {
        let mut database = Database::with(&[
            "CREATE TABLE sales (id INT PRIMARY KEY, at TIMESTAMP, g TEXT, amount INT)",
            "INSERT INTO sales VALUES (1, '2026-01-01', 'a', 5)",
            "CREATE ROLLUP daily ON sales USING time_bucket('1 day', at) GROUP BY g \
             AGGREGATES SUM(amount) AS total",
            &format!("ALTER TABLE sales ALTER COLUMN amount TYPE {data_type}"),
        ]);
        let table = || {
            sql("SELECT SUM(amount) AS total FROM sales GROUP BY time_bucket('1 day', at), g")
                .types(&[oid])
                .returns(&["5"])
        };
        let (table, refreshed_table) = (table(), table());
        let refreshed_rollup = sql("SELECT total FROM __cassie_rollup_daily")
            .types(&[oid])
            .returns(&["5"]);
        database.differences(&[
            table,
            sql("REFRESH ROLLUP daily").succeeds(),
            refreshed_table,
            refreshed_rollup,
        ])
    };

    // Act
    let differences = [("SMALLINT", 20), ("BIGINT", 1700)]
        .map(|(data_type, oid)| answers(data_type, oid))
        .concat();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
