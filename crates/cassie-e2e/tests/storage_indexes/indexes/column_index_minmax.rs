//! A column index must not change the answer of `MIN`, `MAX` or a filter on a
//! type whose stored form does not sort like its values (#2019).

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use crate::support_sql as support;

type Outcome = Result<Vec<Vec<Value>>, String>;

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn outcome(cassie: &Cassie, session: &CassieSession, sql: &str) -> Outcome {
    cassie
        .execute_sql(session, sql, vec![])
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

fn scans(cassie: &Cassie) -> u64 {
    cassie.metrics()["aggregate_acceleration"]["scans"]
        .as_u64()
        .unwrap_or_default()
}

/// The answers of `queries` on `t (v data_type)` before and after the column
/// index exists, and the number of aggregates answered from its summaries.
fn around_index(
    setup: &[&str],
    data_type: &str,
    values: &[&str],
    queries: &[&str],
) -> (Vec<Outcome>, Vec<Outcome>, u64) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = support::new_in_memory_cassie().expect("create Cassie");
        let session = cassie.create_session("tester", None);
        for sql in setup {
            run(&cassie, &session, sql);
        }
        run(
            &cassie,
            &session,
            &format!("CREATE TABLE t (v {data_type})"),
        );
        for value in values {
            run(
                &cassie,
                &session,
                &format!("INSERT INTO t VALUES ({value})"),
            );
        }
        let answers = || {
            queries
                .iter()
                .map(|sql| outcome(&cassie, &session, sql))
                .collect::<Vec<_>>()
        };
        let before = answers();
        run(
            &cassie,
            &session,
            "CREATE INDEX t_v ON t USING column (v) WITH (segment_size = 2)",
        );
        let scanned = scans(&cassie);
        let after = answers();
        (before, after, scans(&cassie) - scanned)
    })
}

const EXTREMES: &str = "SELECT MIN(v), MAX(v) FROM t";

fn assert_extremes_unchanged(setup: &[&str], data_type: &str, values: &[&str]) -> u64 {
    let (before, after, scans) = around_index(setup, data_type, values, &[EXTREMES]);
    assert!(before[0].is_ok(), "{data_type}: {:?}", before[0]);
    assert_eq!(after, before, "{data_type}");
    scans
}

#[test]
fn should_keep_numeric_extremes_given_a_column_index() {
    // Arrange
    let values = ["9.50", "100.00", "-5.25", "NULL", "-40.00"];

    // Act
    let scans = assert_extremes_unchanged(&[], "NUMERIC(18,2)", &values);

    // Assert
    assert_eq!(scans, 0, "NUMERIC extremes must read the rows");
}

#[test]
fn should_keep_interval_extremes_given_a_column_index() {
    // Arrange
    let values = ["'2 days'", "'10 hours'", "NULL", "'-1 day'", "'1 month'"];

    // Act
    let scans = assert_extremes_unchanged(&[], "INTERVAL", &values);

    // Assert
    assert_eq!(scans, 0, "INTERVAL extremes must read the rows");
}

#[test]
fn should_keep_enum_extremes_given_a_column_index() {
    // Arrange
    let setup = ["CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')"];
    let values = ["'happy'", "NULL", "'sad'", "'ok'"];

    // Act
    let scans = assert_extremes_unchanged(&setup, "mood", &values);

    // Assert
    assert_eq!(scans, 0, "enum extremes must read the rows");
}

#[test]
fn should_keep_timestamptz_extremes_given_a_column_index() {
    // Arrange
    let values = [
        "'2026-01-05 10:00:00+00'",
        "NULL",
        "'1969-07-20 20:17:00+00'",
        "'2026-01-05 10:00:00.5+00'",
        "'10000-01-01 00:00:00+00'",
    ];

    // Act
    let scans = assert_extremes_unchanged(&[], "TIMESTAMPTZ", &values);

    // Assert
    assert_eq!(scans, 0, "TIMESTAMPTZ extremes must read the rows");
}

#[test]
fn should_refuse_network_extremes_given_a_column_index() {
    // Arrange
    let values = ["'9.0.0.1'", "NULL", "'10.0.0.1'"];

    // Act
    let (before, after, scans) = around_index(&[], "INET", &values, &[EXTREMES]);

    // Assert: there is no `min(inet)` here, and an index must not invent one.
    assert_eq!(after, before);
    assert_eq!(scans, 0, "INET extremes must not come from the summaries");
}

#[test]
fn should_keep_numeric_domain_extremes_given_a_column_index() {
    // Arrange
    let setup = ["CREATE DOMAIN price AS NUMERIC(10,2)"];
    let values = ["9.50", "100.00", "NULL", "-5.00"];

    // Act
    let scans = assert_extremes_unchanged(&setup, "price", &values);

    // Assert
    assert_eq!(scans, 0, "domain extremes must follow the base type");
}

#[test]
fn should_keep_other_extremes_given_a_column_index() {
    // Arrange
    let cases: [(&str, &[&str]); 7] = [
        (
            "DATE",
            &["'2026-01-05'", "NULL", "'1969-07-20'", "'10000-01-01'"],
        ),
        ("TIME", &["'10:00:00'", "NULL", "'09:59:59.5'"]),
        (
            "TIMESTAMP",
            &[
                "'2026-01-05 10:00:00'",
                "NULL",
                "'1969-07-20 20:17:00'",
                "'10000-01-01 00:00:00'",
            ],
        ),
        ("REAL", &["9.5", "100", "NULL", "-5"]),
        ("BOOLEAN", &["true", "NULL", "false"]),
        (
            "UUID",
            &[
                "'f0000000-0000-0000-0000-000000000000'",
                "NULL",
                "'0A000000-0000-0000-0000-000000000000'",
            ],
        ),
        ("BYTEA", &["'\\x10'", "NULL", "'\\x0AFF'"]),
    ];

    for (data_type, values) in cases {
        // Act
        let (before, after, _) = around_index(&[], data_type, values, &[EXTREMES]);

        // Assert
        assert_eq!(after, before, "{data_type}");
    }
}

#[test]
fn should_answer_sortable_extremes_from_column_summaries() {
    // Arrange
    let cases: [(&str, &[&str]); 4] = [
        ("INT", &["9", "100", "NULL", "-40"]),
        ("BIGINT", &["9", "-100", "NULL"]),
        ("FLOAT", &["9.5", "100", "NULL", "-5.25"]),
        ("TEXT", &["'b'", "NULL", "'B'", "'-1'"]),
    ];

    for (data_type, values) in cases {
        // Act
        let scans = assert_extremes_unchanged(&[], data_type, values);

        // Assert
        assert_eq!(scans, 1, "{data_type} extremes come from the summaries");
    }
}

#[test]
fn should_keep_numeric_filter_results_given_a_column_index() {
    // Arrange
    let values = ["9.50", "100.00", "NULL", "-5.25", "-40.00"];
    let queries = [
        "SELECT v FROM t WHERE v < 10 ORDER BY v",
        "SELECT v FROM t WHERE v > 10 ORDER BY v",
        "SELECT COUNT(*) FROM t WHERE v < 10",
        "SELECT MIN(v), MAX(v) FROM t WHERE v BETWEEN -10 AND 200",
        "SELECT v FROM t ORDER BY v LIMIT 2",
    ];

    // Act
    let (before, after, _) = around_index(&[], "NUMERIC(18,2)", &values, &queries);

    // Assert
    assert_eq!(after, before);
}
