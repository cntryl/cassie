//! Aggregate filters and arguments see the statement's session and routines,
//! as a plain SELECT does.
use crate::app::{Cassie, CassieSession};
use crate::types::Value;

/// New York dates of the two instants: 2026-01-01 and 2026-01-02.
fn fixture_with_workers(workers: usize) -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_aggregation_workers = workers;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "SET TIME ZONE 'America/New_York'",
        "CREATE TABLE e (at TIMESTAMPTZ, g INT, note TEXT)",
        "INSERT INTO e VALUES ('2026-01-02 02:00:00+00', 1, 'a'), \
            ('2026-01-02 12:00:00+00', 2, 'b')",
        "CREATE FUNCTION plus_one(value INT) RETURNS INT AS 'value + 1'",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

fn fixture() -> (Cassie, CassieSession) {
    fixture_with_workers(1)
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .expect("query")
        .rows()
        .to_vec()
}

const ZONED: [&str; 5] = [
    "at < TIMESTAMPTZ '2026-01-02 00:00:00'",
    "CAST(at AS date) = DATE '2026-01-01'",
    "date_trunc('day', at) = TIMESTAMPTZ '2026-01-01 00:00:00-05'",
    "extract(day FROM at) = 1",
    "to_char(at, 'YYYY-MM-DD') = '2026-01-01'",
];

/// The answers of each aggregate form of `predicate`, after the plain rows.
fn aggregate_forms(
    cassie: &Cassie,
    session: &CassieSession,
    predicate: &str,
) -> Vec<Vec<Vec<Value>>> {
    [
        format!("SELECT g FROM e WHERE {predicate}"),
        format!("SELECT COUNT(*) FROM e WHERE {predicate}"),
        format!("SELECT COUNT(*) FILTER (WHERE {predicate}) FROM e"),
        format!("SELECT g, COUNT(*) FROM e WHERE {predicate} GROUP BY g"),
        format!("SELECT g, COUNT(*) FILTER (WHERE {predicate}) FROM e GROUP BY g"),
    ]
    .iter()
    .map(|sql| rows(cassie, session, sql))
    .collect()
}

#[test]
fn should_filter_aggregates_in_the_session_time_zone() {
    // Arrange
    let (cassie, session) = fixture();
    let one = vec![vec![Value::Int64(1)]];
    let expected = vec![
        one.clone(),
        one.clone(),
        one,
        vec![vec![Value::Int64(1), Value::Int64(1)]],
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(2), Value::Int64(0)],
        ],
    ];

    for predicate in ZONED {
        // Act
        let found = aggregate_forms(&cassie, &session, predicate);

        // Assert
        assert_eq!(found, expected, "{predicate}");
    }
}

#[test]
fn should_filter_parallel_aggregates_in_the_session_time_zone() {
    // Arrange
    let (cassie, session) = fixture_with_workers(4);
    let later = vec!["('2026-03-05 12:00:00+00', 3, 'c')"; 3_000].join(", ");
    cassie
        .execute_sql(&session, &format!("INSERT INTO e VALUES {later}"), vec![])
        .expect("rows");

    // Act
    let counted = rows(
        &cassie,
        &session,
        "SELECT COUNT(*) FROM e WHERE CAST(at AS date) = DATE '2026-01-01'",
    );
    let grouped = rows(
        &cassie,
        &session,
        "SELECT g, COUNT(*) FROM e WHERE CAST(at AS date) = DATE '2026-01-01' GROUP BY g",
    );

    // Assert
    assert_eq!(counted, [vec![Value::Int64(1)]]);
    assert_eq!(grouped, [vec![Value::Int64(1), Value::Int64(1)]]);
}

#[test]
fn should_evaluate_aggregate_arguments_in_the_session_time_zone() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT MIN(CAST(at AS date)), MAX(CAST(at AS date)) FROM e";

    // Act
    let typed = rows(&cassie, &session, sql);
    let by_rows = rows(&cassie, &session, &format!("{sql} LIMIT 10"));

    // Assert
    assert_eq!(typed, by_rows);
}

#[test]
fn should_call_session_or_user_functions_in_aggregate_filters() {
    // Arrange
    let (cassie, session) = fixture();
    let cases = [
        (
            "SELECT COUNT(*) FROM e WHERE current_setting('TimeZone') = 'America/New_York'",
            vec![vec![Value::Int64(2)]],
        ),
        (
            "SELECT COUNT(*) FROM e WHERE plus_one(g) = 2",
            vec![vec![Value::Int64(1)]],
        ),
        (
            "SELECT COUNT(*) FILTER (WHERE plus_one(g) = 3) FROM e",
            vec![vec![Value::Int64(1)]],
        ),
        (
            "SELECT g, COUNT(*) FROM e WHERE plus_one(g) = 2 GROUP BY g",
            vec![vec![Value::Int64(1), Value::Int64(1)]],
        ),
        (
            "SELECT g, COUNT(*) FROM e GROUP BY g HAVING plus_one(g) = 3",
            vec![vec![Value::Int64(2), Value::Int64(1)]],
        ),
    ];

    for (sql, expected) in cases {
        // Act
        let found = rows(&cassie, &session, sql);

        // Assert
        assert_eq!(found, expected, "{sql}");
    }
}

#[test]
fn should_hash_each_row_in_an_aggregate_filter() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let found = rows(
        &cassie,
        &session,
        "SELECT COUNT(*) FROM e WHERE md5(note) = md5('a')",
    );

    // Assert
    assert_eq!(found, [vec![Value::Int64(1)]]);
}
