//! `MIN` and `MAX` that a column index answers from its summaries are values of
//! the type of the column, as they are over the rows: they join, sort and take
//! part in calculations. The named answers are those of PostgreSQL 18.6.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use crate::support_sql as support;

/// A column of a table whose ids count from 1 in the order of `values`.
struct Column {
    data_type: &'static str,
    values: &'static [&'static str],
    /// The ids of the rows that hold the smallest and the largest value.
    extreme_ids: [i64; 2],
    /// What to take from an extreme, and what the smallest and the largest
    /// value are without it.
    step: &'static str,
    stepped: [&'static str; 2],
}

const TIMESTAMPS: &[&str] = &[
    "'2026-01-05 10:00:00.5'",
    "'0044-03-15 10:00:00 BC'",
    "NULL",
    "'12000-02-29 10:00:00'",
    "'0001-12-31 23:59:59 BC'",
];

const COLUMNS: [Column; 7] = [
    Column {
        data_type: "DATE",
        values: &[
            "'2026-01-05'",
            "'0044-03-15 BC'",
            "NULL",
            "'12000-02-29'",
            "'0001-12-31 BC'",
        ],
        extreme_ids: [2, 4],
        step: "1 day",
        stepped: ["0044-03-14 00:00:00 BC", "12000-02-28 00:00:00"],
    },
    Column {
        data_type: "DATE",
        values: &[
            "'2026-01-05'",
            "'infinity'",
            "NULL",
            "'0044-03-15 BC'",
            "'-infinity'",
        ],
        extreme_ids: [5, 2],
        step: "1 day",
        stepped: ["-infinity", "infinity"],
    },
    Column {
        data_type: "TIMESTAMP",
        values: TIMESTAMPS,
        extreme_ids: [2, 4],
        step: "1 day",
        stepped: ["0044-03-14 10:00:00 BC", "12000-02-28 10:00:00"],
    },
    Column {
        data_type: "TIMESTAMP",
        values: &[
            "'2026-01-05 10:00:00'",
            "'infinity'",
            "NULL",
            "'12000-02-29 10:00:00'",
            "'-infinity'",
        ],
        extreme_ids: [5, 2],
        step: "1 day",
        stepped: ["-infinity", "infinity"],
    },
    Column {
        data_type: "TIMESTAMP(3)",
        values: TIMESTAMPS,
        extreme_ids: [2, 4],
        step: "1 day",
        stepped: ["0044-03-14 10:00:00 BC", "12000-02-28 10:00:00"],
    },
    Column {
        data_type: "TIMESTAMPTZ",
        values: TIMESTAMPS,
        extreme_ids: [2, 4],
        step: "1 day",
        stepped: ["0044-03-14 10:00:00+00 BC", "12000-02-28 10:00:00+00"],
    },
    Column {
        data_type: "TIME",
        values: &[
            "'10:00:00'",
            "'09:59:59.5'",
            "NULL",
            "'24:00:00'",
            "'00:30:00'",
        ],
        extreme_ids: [5, 4],
        step: "1 hour",
        stepped: ["23:30:00", "23:00:00"],
    },
];

const FUNCTIONS: [&str; 2] = ["MIN", "MAX"];

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The answer to `sql` over the table that takes the place of `{t}`.
fn outcome(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    table: &str,
) -> Result<Vec<Vec<Value>>, String> {
    cassie
        .execute_sql(session, &sql.replace("{t}", table), vec![])
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

fn summary_scans(cassie: &Cassie) -> u64 {
    cassie.metrics()["aggregate_acceleration"]["scans"]
        .as_u64()
        .unwrap_or_default()
}

/// Creates `plain` and `indexed` with the same rows; only `indexed` has a
/// column index, in segments of two rows.
fn with_tables(data_type: &str, values: &[&str], test: impl FnOnce(&Cassie, &CassieSession)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = support::new_in_memory_cassie().expect("create Cassie");
        let session = cassie.create_session("tester", None);
        for sql in [
            "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
            "CREATE DOMAIN day AS DATE",
            "CREATE DOMAIN moment AS TIMESTAMP",
        ] {
            run(&cassie, &session, sql);
        }
        for table in ["plain", "indexed"] {
            run(
                &cassie,
                &session,
                &format!("CREATE TABLE {table} (id INT, v {data_type})"),
            );
            for (index, value) in values.iter().enumerate() {
                run(
                    &cassie,
                    &session,
                    &format!("INSERT INTO {table} VALUES ({}, {value})", index + 1),
                );
            }
        }
        run(
            &cassie,
            &session,
            "CREATE INDEX indexed_v ON indexed USING column (v, id) WITH (segment_size = 2)",
        );
        test(&cassie, &session);
    });
}

#[test]
fn should_join_rows_to_the_extremes_of_an_indexed_date_column() {
    // Arrange
    let joins = [
        "SELECT t.id FROM {t} t JOIN (SELECT {f}(v) AS m FROM {t}) q ON t.v = q.m",
        "WITH q AS (SELECT {f}(v) AS m FROM {t}) SELECT t.id FROM {t} t JOIN q ON t.v = q.m",
        "SELECT t.id FROM {t} t, (SELECT {f}(v) AS m FROM {t}) q WHERE t.v = q.m",
        "SELECT id FROM {t} WHERE v = (SELECT {f}(v) FROM {t})",
    ];
    for column in &COLUMNS {
        with_tables(column.data_type, column.values, |cassie, session| {
            for (function, id) in FUNCTIONS.iter().zip(column.extreme_ids) {
                for join in joins {
                    let sql = join.replace("{f}", function);

                    // Act
                    let found = outcome(cassie, session, &sql, "indexed");

                    // Assert
                    assert_eq!(
                        found,
                        Ok(vec![vec![Value::Int64(id)]]),
                        "{} {sql}",
                        column.data_type
                    );
                }
            }
        });
    }
}

#[test]
fn should_calculate_with_the_extremes_of_an_indexed_date_column() {
    // Arrange
    for column in &COLUMNS {
        with_tables(column.data_type, column.values, |cassie, session| {
            for (function, stepped) in FUNCTIONS.iter().zip(column.stepped) {
                let sql = format!(
                    "SELECT m - INTERVAL '{}' FROM (SELECT {function}(v) AS m FROM {{t}}) q",
                    column.step
                );

                // Act
                let found = outcome(cassie, session, &sql, "indexed");

                // Assert
                assert_eq!(
                    found,
                    Ok(vec![vec![Value::String(stepped.to_owned())]]),
                    "{} {sql}",
                    column.data_type
                );
            }
        });
    }
}

#[test]
fn should_sort_the_extremes_of_an_indexed_date_column_among_its_rows() {
    // Arrange
    for column in &COLUMNS {
        with_tables(column.data_type, column.values, |cassie, session| {
            for function in FUNCTIONS {
                let sql = format!(
                    "SELECT m FROM (SELECT v AS m FROM {{t}} \
                     UNION ALL SELECT {function}(v) FROM {{t}}) q ORDER BY m"
                );
                let expected = outcome(cassie, session, &sql, "plain");

                // Act
                let found = outcome(cassie, session, &sql, "indexed");

                // Assert
                assert_eq!(expected.as_ref().map(Vec::len), Ok(6), "{sql}");
                assert_eq!(found, expected, "{} {sql}", column.data_type);
            }
        });
    }
}

#[test]
fn should_give_null_extremes_of_an_indexed_date_column_without_dates() {
    // Arrange
    let sql = "SELECT low IS NULL, high IS NULL, low - high IS NULL \
               FROM (SELECT MIN(v) AS low, MAX(v) AS high FROM {t}) q";
    let contents: [&[&str]; 2] = [&[], &["NULL", "NULL", "NULL"]];
    for column in &COLUMNS {
        for values in contents {
            with_tables(column.data_type, values, |cassie, session| {
                // Act
                let found = outcome(cassie, session, sql, "indexed");

                // Assert
                assert_eq!(
                    found,
                    Ok(vec![vec![Value::Bool(true); 3]]),
                    "{} {values:?}",
                    column.data_type
                );
            });
        }
    }
}

#[test]
fn should_answer_date_extremes_as_values_from_column_summaries() {
    // Arrange
    let sql = "SELECT to_jsonb(q) FROM (SELECT MIN(v) AS low, MAX(v) AS high FROM {t}) q";
    for column in &COLUMNS {
        let summarized = matches!(column.data_type, "DATE" | "TIMESTAMP");
        with_tables(column.data_type, column.values, |cassie, session| {
            let expected = outcome(cassie, session, sql, "plain");
            let scanned = summary_scans(cassie);

            // Act
            let found = outcome(cassie, session, sql, "indexed");

            // Assert
            assert!(expected.is_ok(), "{expected:?}");
            assert_eq!(found, expected, "{}", column.data_type);
            assert_eq!(
                summary_scans(cassie) - scanned,
                u64::from(summarized),
                "{}",
                column.data_type
            );
        });
    }
}

#[test]
fn should_aggregate_an_indexed_column_of_any_type_as_its_rows() {
    // Arrange
    let columns: [(&str, &[&str]); 17] = [
        ("SMALLINT", &["2", "-3", "NULL", "10"]),
        ("INT", &["2", "-3", "NULL", "10"]),
        ("BIGINT", &["2", "-3", "NULL", "9007199254740993"]),
        ("DOUBLE PRECISION", &["2.5", "-3", "NULL", "10"]),
        ("REAL", &["2.5", "-3", "NULL", "10"]),
        ("NUMERIC(10,2)", &["2.5", "-3", "NULL", "10"]),
        ("TEXT", &["'b'", "'a'", "NULL", "'10'"]),
        ("VARCHAR(5)", &["'b'", "'a'", "NULL", "'10'"]),
        ("CHAR(5)", &["'b'", "'a'", "NULL", "'10'"]),
        ("BYTEA", &["'\\x02'", "'\\x00'", "NULL", "'\\xff01'"]),
        ("INTERVAL", &["'1 day'", "'-1 hour'", "NULL", "'1 month'"]),
        ("BOOLEAN", &["true", "false", "NULL"]),
        (
            "UUID",
            &[
                "'00000000-0000-0000-0000-000000000002'",
                "'00000000-0000-0000-0000-000000000001'",
                "NULL",
            ],
        ),
        ("JSONB", &["'{\"a\": 1}'", "'2'", "NULL"]),
        ("mood", &["'happy'", "'sad'", "NULL", "'ok'"]),
        ("day", &["'2026-01-05'", "'0044-03-15 BC'", "NULL"]),
        (
            "moment",
            &["'2026-01-05 10:00:00'", "'12000-02-29 10:00:00'", "NULL"],
        ),
    ];
    let statements = [
        "SELECT MIN(v), MAX(v) FROM {t}",
        "SELECT to_jsonb(q) FROM (SELECT MIN(v) AS low, MAX(v) AS high FROM {t}) q",
        "SELECT t.id FROM {t} t JOIN (SELECT MIN(v) AS m FROM {t}) q ON t.v = q.m",
        "SELECT t.id FROM {t} t JOIN (SELECT MAX(v) AS m FROM {t}) q ON t.v = q.m",
        "SELECT total / 2, mean * 2 FROM (SELECT SUM(v) AS total, AVG(v) AS mean FROM {t}) q",
        "SELECT v, COUNT(*) FROM {t} GROUP BY v ORDER BY v",
        "SELECT t.id FROM {t} t JOIN (SELECT DISTINCT v AS m FROM {t}) q ON t.v = q.m ORDER BY 1",
        "SELECT t.id FROM {t} t JOIN (SELECT v AS m FROM {t} ORDER BY v LIMIT 2) q \
         ON t.v = q.m ORDER BY 1",
    ];
    let mut differing = Vec::new();

    // Act
    for (data_type, values) in columns {
        with_tables(data_type, values, |cassie, session| {
            for sql in statements {
                let rows = outcome(cassie, session, sql, "plain");
                let summarized = outcome(cassie, session, sql, "indexed");
                if summarized != rows {
                    differing.push(format!("{data_type}: {sql}: {summarized:?}, not {rows:?}"));
                }
            }
        });
    }

    // Assert
    assert_eq!(differing, Vec::<String>::new());
}
