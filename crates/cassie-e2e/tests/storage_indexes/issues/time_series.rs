//! Open issues about time series: each test shows the right answers.

use crate::support_sql_script::{sql, Database, Step};

/// Refs #2389.
#[test]
fn should_find_a_partition_by_the_value_of_a_numeric_constant() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e1 (tenant NUMERIC, ts TIMESTAMP, v INT)",
        "INSERT INTO e1 VALUES (1.0, '2026-01-01', 1), (1.0, '2026-01-02', 2), (1.0, \
         '2026-01-03', 3)",
        "CREATE INDEX e1_ts ON e1 USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = tenant)",
    ]);
    let script = [
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1.0 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1.00 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2389. Rows written as `1`, `1.0` and `1.00` are one partition, for literals and
/// for parameters.
#[test]
fn should_keep_every_spelling_of_a_number_in_one_partition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e1 (tenant NUMERIC, ts TIMESTAMP, v INT)",
        "CREATE INDEX e1_ts ON e1 USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = tenant)",
        "INSERT INTO e1 VALUES (1, '2026-01-01', 1), (1.0, '2026-01-02', 2), (1.00, \
         '2026-01-03', 3)",
    ]);
    let query = "SELECT count(*) FROM e1 WHERE tenant = $1 AND ts >= '2026-01-01' AND ts < \
                 '2026-02-01'";
    let script = [
        sql(
            "SELECT count(*) FROM e1 WHERE tenant = 1 AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["3"]),
        sql(query).bind(&["1"]).returns(&["3"]),
        sql(query).bind(&["1.000"]).returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2389. Other partition types whose values have more than one spelling.
#[test]
fn should_find_a_partition_by_any_spelling_of_its_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE z (k TIMESTAMPTZ, ts TIMESTAMP)",
        "CREATE TABLE u (k UUID, ts TIMESTAMP)",
        "CREATE TABLE b (k BOOLEAN, ts TIMESTAMP)",
        "CREATE INDEX z_ts ON z USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        "CREATE INDEX u_ts ON u USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        "CREATE INDEX b_ts ON b USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        "INSERT INTO z VALUES ('2026-01-01T00:00:00Z', '2026-01-01')",
        "INSERT INTO u VALUES ('a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2026-01-01')",
        "INSERT INTO b VALUES (true, '2026-01-01')",
    ]);
    let script = [
        sql(
            "SELECT count(*) FROM z WHERE k = '2026-01-01T01:00:00+01:00' AND ts >= \
             '2026-01-01' AND ts < '2026-02-01'",
        )
        .returns(&["1"]),
        sql(
            "SELECT count(*) FROM u WHERE k = '{A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11}' AND \
             ts >= '2026-01-01' AND ts < '2026-02-01'",
        )
        .returns(&["1"]),
        sql(
            "SELECT count(*) FROM b WHERE k = 'yes' AND ts >= '2026-01-01' AND ts < \
             '2026-02-01'",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A column type, two spellings of one stored value, and constants equal to it.
type Spellings = (
    &'static str,
    [&'static str; 2],
    &'static [&'static str],
    &'static [&'static str],
);

const SPELLINGS: &[Spellings] = &[
    (
        "NUMERIC",
        ["1", "1.0"],
        &["1", "1.00", "'1.0'"],
        &["1", "1.000"],
    ),
    ("NUMERIC", ["0", "0.00"], &["0", "-0.0"], &["0"]),
    (
        "INTEGER",
        ["1", "1"],
        &["1", "1.0", "'1'", "'01'"],
        &["1", "01"],
    ),
    (
        "BIGINT",
        ["1", "1"],
        &["1", "1.0", "'01'", "1::numeric(4,2)"],
        &["1", "01"],
    ),
    (
        "DOUBLE PRECISION",
        ["1", "1.0"],
        &["1", "1.0", "'1e0'"],
        &["1", "1.0"],
    ),
    ("REAL", ["0.1", "0.1"], &["0.1::real", "'0.1'"], &["0.1"]),
    (
        "BOOLEAN",
        ["true", "'yes'"],
        &["true", "'yes'", "'t'"],
        &["true", "on"],
    ),
    (
        "CHAR(4)",
        ["'a'", "'a  '"],
        &["'a'", "'a   '"],
        &["a", "a  "],
    ),
    ("VARCHAR(4)", ["'a'", "'a'"], &["'a'"], &["a"]),
    (
        "DATE",
        ["'2026-01-02'", "'2026-01-02'"],
        &["'2026-01-02'", "'20260102'", "'Jan 2 2026'"],
        &["2026-01-02", "20260102"],
    ),
    (
        "TIMESTAMP",
        ["'2026-01-02'", "'2026-01-02 00:00:00'"],
        &["'2026-01-02'", "'2026-01-02T00:00:00'"],
        &["2026-01-02"],
    ),
    (
        "TIMESTAMPTZ",
        ["'2026-01-02T00:00:00Z'", "'2026-01-02T01:00:00+01:00'"],
        &["'2026-01-02T02:00:00+02:00'"],
        &["2026-01-02T00:00:00Z", "2026-01-02 02:00:00+02"],
    ),
    (
        "UUID",
        [
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
            "'{A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11}'",
        ],
        &[
            "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
            "'{A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11}'",
        ],
        &["A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11"],
    ),
    (
        "TIMETZ",
        ["'10:00+00'", "'10:00:00+00'"],
        &["'10:00+00:00'"],
        &["10:00+00"],
    ),
    (
        "JSONB",
        ["'{\"a\": 1}'", "'{\"a\":1.0}'"],
        &["'{\"a\":1}'"],
        &["{\"a\": 1.00}"],
    ),
    ("NUMERIC[]", ["'{1}'", "'{1.0}'"], &["'{1.00}'"], &["{1}"]),
    (
        "INTERVAL",
        ["'1 day'", "'24 hours'"],
        &["'1 day'", "'24 hours'"],
        &["1 day", "24 hours"],
    ),
    (
        "BYTEA",
        ["'\\x01'", "'\\001'"],
        &["'\\x01'", "'\\001'"],
        &["\\x01"],
    ),
];

/// The differences of one script on a table that is partitioned by `k`.
fn partition_differences(data_type: &str, rows: &str, script: &[Step]) -> String {
    let mut database = Database::with(&[
        &format!("CREATE TABLE s (v INT, k {data_type}, ts TIMESTAMP)"),
        "CREATE INDEX s_ts ON s USING time_series (ts) WITH (bucket_width = '1 day', \
         partition_by = k)",
        &format!("INSERT INTO s VALUES {rows}"),
    ]);
    let differences = database.differences(script);
    if differences.is_empty() {
        differences
    } else {
        format!("{data_type}\n{differences}")
    }
}

/// Refs #2389. A row read narrows to one partition only when the constant names
/// every spelling that the column may hold.
#[test]
fn should_read_every_spelling_of_a_partition_value() {
    // Arrange
    let query = |constant: &str| {
        let text =
            format!("SELECT v FROM s WHERE k = {constant} AND ts >= '2026-01-01' ORDER BY v");
        sql(&text).returns(&["1", "2"])
    };

    // Act
    let differences = SPELLINGS
        .iter()
        .map(|(data_type, [first, second], literals, parameters)| {
            let rows = format!("(1, {first}, '2026-01-01'), (2, {second}, '2026-01-02')");
            let script = literals
                .iter()
                .map(|literal| query(literal))
                .chain(parameters.iter().map(|value| query("$1").bind(&[value])))
                .collect::<Vec<_>>();
            partition_differences(data_type, &rows, &script)
        })
        .collect::<String>();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2389. The client may declare another type than the column has.
#[test]
fn should_read_the_partition_of_a_parameter_declared_with_another_type() {
    // Arrange
    let (bigint, real, float, numeric) = (20, 700, 701, 1700);
    let (date, timestamp, timestamptz) = (1082, 1114, 1184);
    let columns = [
        (
            "INTEGER",
            "1",
            vec![(numeric, "1.0"), (float, "1"), (bigint, "1")],
        ),
        (
            "DOUBLE PRECISION",
            "1",
            vec![(numeric, "1.00"), (bigint, "1")],
        ),
        ("DOUBLE PRECISION", "0.1::real", vec![(real, "0.1")]),
        (
            "DATE",
            "'2026-01-02'",
            vec![
                (timestamp, "2026-01-02 00:00:00"),
                (timestamptz, "2026-01-02 00:00:00+00"),
            ],
        ),
        (
            "TIMESTAMP",
            "'2026-01-02'",
            vec![
                (timestamptz, "2026-01-02 02:00:00+02"),
                (date, "2026-01-02"),
            ],
        ),
    ];

    // Act
    let differences = columns
        .into_iter()
        .map(|(data_type, stored, parameters)| {
            let script = parameters
                .iter()
                .map(|(oid, value)| {
                    sql("SELECT v FROM s WHERE k = $1 AND ts >= '2026-01-01'")
                        .declare(&[*oid])
                        .bind(&[value])
                        .returns(&["1"])
                })
                .collect::<Vec<_>>();
            partition_differences(data_type, &format!("(1, {stored}, '2026-01-01')"), &script)
        })
        .collect::<String>();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2752. The error does not depend on the rows in the range of the query.
#[test]
fn should_report_invalid_text_of_a_parameter_when_no_row_is_in_range() {
    // Arrange
    const NAME: i32 = 19;
    let columns = [
        ("DATE", "2026-01-02"),
        ("TIME", "10:00:00"),
        ("TIMESTAMP", "2026-01-02 00:00:00"),
        ("TIMESTAMPTZ", "2026-01-02 00:00:00+00"),
        ("INTERVAL", "1 day"),
    ];
    let filters = [
        "k = $1",
        "(k = $1 OR v = 9)",
        "NOT (k = $1)",
        "k <> $1",
        "k > $1",
        "k IS NOT DISTINCT FROM $1",
    ];

    // Act
    let differences = columns
        .map(|(data_type, valid)| {
            let script = filters
                .iter()
                .flat_map(|filter| {
                    let query =
                        format!("SELECT v FROM s WHERE {filter} AND ts >= '2030-01-01' ORDER BY v");
                    [
                        sql(&query).declare(&[NAME]).bind(&[valid]).returns(&[]),
                        sql(&query).declare(&[NAME]).bind(&["x"]).fails("22007"),
                    ]
                })
                .collect::<Vec<_>>();
            partition_differences(data_type, &format!("(1, '{valid}', '2026-01-01')"), &script)
        })
        .concat();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2752. The text of a NAME parameter that is not a value of the
/// partition column is an error, as it is without the index.
#[test]
fn should_report_invalid_text_of_a_name_parameter_on_a_partition_column() {
    // Arrange
    const NAME: i32 = 19;
    let columns = [
        ("DATE", "2026-01-02", "10:00"),
        ("TIME", "10:00:00", "2026-01-02"),
        ("TIMESTAMP", "2026-01-02 00:00:00", "10:00"),
    ];
    let query = "SELECT v FROM s WHERE k = $1 AND ts >= '2026-01-01' ORDER BY v";

    // Act
    let differences = columns
        .map(|(data_type, valid, invalid)| {
            let script = [
                sql(query).declare(&[NAME]).bind(&[valid]).returns(&["1"]),
                sql(query).declare(&[NAME]).bind(&[invalid]).fails("22007"),
            ];
            partition_differences(data_type, &format!("(1, '{valid}', '2026-01-01')"), &script)
        })
        .concat();

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
