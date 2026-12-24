//! A read through a time-series index compares, sorts and prints the columns as
//! values of their type, like a read of the table. The expected rows are those
//! of `PostgreSQL` 18.6.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use super::support_sql as support;

const ROWS: &str = "INSERT INTO readings VALUES
    (1, '10000-01-01 00:00:00+00', '10000-01-01 00:00:00', 9.50),
    (2, '0044-03-15 12:00:00+00 BC', '0044-03-15 12:00:00 BC', 100.00),
    (3, '2026-05-01 15:00:00+00', '2026-05-01 15:00:00.125', 20.25),
    (4, 'infinity', 'infinity', 3.00),
    (5, '2026-05-01 14:00:00+00', '2026-05-01 14:00:00.250', -1.50),
    (6, '-infinity', '-infinity', 11.00)";

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows()
        .to_vec()
}

/// `readings` in heap and in columnar storage, each with an index on `column`.
fn fixtures(column: &str) -> [(Cassie, CassieSession); 2] {
    ["heap", "columnar"].map(|layout| {
        let cassie = support::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        for statement in [
            &format!(
                "CREATE TABLE readings (
                    id INT, at TIMESTAMPTZ, t3 TIMESTAMP(3), price NUMERIC(10, 2)
                ) USING {layout}"
            ),
            ROWS,
            &format!(
                "CREATE INDEX readings_time ON readings
                 USING time_series ({column}) WITH (bucket_width = '1 hour')"
            ),
        ] {
            run(&cassie, &session, statement);
        }
        (cassie, session)
    })
}

/// The ids of each case as `readings` returns them, which the index answers.
fn answers(cassie: &Cassie, session: &CassieSession, cases: &[(&str, &[i64])]) -> Vec<Vec<i64>> {
    cases
        .iter()
        .map(|(selection, _)| {
            let hits = index_reads(cassie);
            let statement = format!("SELECT id FROM readings WHERE {selection}");
            let rows = run(cassie, session, &statement);
            assert_eq!(index_reads(cassie), hits + 1, "{statement}");
            rows.iter()
                .map(|row| match row.first() {
                    Some(Value::Int64(id)) => *id,
                    other => panic!("expected an id, got {other:?}"),
                })
                .collect()
        })
        .collect()
}

fn index_reads(cassie: &Cassie) -> u64 {
    cassie.metrics()["time_series"]["bucket_native_hits"]
        .as_u64()
        .expect("time-series counter")
}

fn expected(cases: &[(&str, &[i64])]) -> Vec<Vec<i64>> {
    cases.iter().map(|(_, ids)| ids.to_vec()).collect()
}

#[test]
fn should_compare_zoned_timestamps_as_instants_through_an_index() {
    // Arrange
    let cases: [(&str, &[i64]); 7] = [
        ("at > '9000-01-01 00:00:00+00' ORDER BY id", &[1, 4]),
        (
            "at < '10000-06-01 00:00:00+00' ORDER BY id",
            &[1, 2, 3, 5, 6],
        ),
        ("at < '0040-01-01 00:00:00+00 BC' ORDER BY id", &[2, 6]),
        ("at >= '2026-05-01 20:00:00+05:30' ORDER BY id", &[1, 3, 4]),
        (
            "at BETWEEN '0044-01-01 00:00:00+00 BC' AND '2026-05-01 14:00:00+00' ORDER BY id",
            &[2, 5],
        ),
        ("at > '-infinity' ORDER BY at", &[2, 5, 3, 1, 4]),
        ("at < 'infinity' ORDER BY at DESC", &[1, 3, 5, 2, 6]),
    ];

    for (cassie, session) in fixtures("at") {
        // Act
        let answered = answers(&cassie, &session, &cases);

        // Assert
        assert_eq!(answered, expected(&cases));
    }
}

#[test]
fn should_compare_rounded_timestamps_as_values_through_an_index() {
    // Arrange
    let cases: [(&str, &[i64]); 4] = [
        ("t3 > '9000-01-01 00:00:00' ORDER BY id", &[1, 4]),
        ("t3 > '-infinity' ORDER BY t3", &[2, 5, 3, 1, 4]),
        ("t3 > DATE '2026-05-01' ORDER BY id", &[1, 3, 4, 5]),
        (
            "t3 >= '2026-05-01 14:00:00.25' AND t3 <= '2026-05-01 15:00:00.125' ORDER BY t3 DESC",
            &[3, 5],
        ),
    ];

    for (cassie, session) in fixtures("t3") {
        // Act
        let answered = answers(&cassie, &session, &cases);

        // Assert
        assert_eq!(answered, expected(&cases));
    }
}

#[test]
fn should_sort_numbers_by_value_through_a_time_series_index() {
    // Arrange
    let cases: [(&str, &[i64]); 2] = [
        ("at > '-infinity' ORDER BY price", &[5, 4, 1, 3, 2]),
        ("at > '-infinity' AND price > 9.75 ORDER BY id", &[2, 3]),
    ];

    for (cassie, session) in fixtures("at") {
        // Act
        let answered = answers(&cassie, &session, &cases);

        // Assert
        assert_eq!(answered, expected(&cases));
    }
}

#[test]
fn should_read_the_time_zone_of_the_session_through_an_index() {
    // Arrange
    let local_hour: [(&str, &[i64]); 1] = [(
        "at >= TIMESTAMP '2026-05-01 19:00:00' AND at < TIMESTAMP '2026-05-01 20:00:00'",
        &[5],
    )];
    let ranged = "SELECT at FROM readings
        WHERE at >= '2026-05-01 14:30:00+00' AND at < '2026-05-02 00:00:00+00'";

    for (cassie, session) in fixtures("at") {
        run(&cassie, &session, "SET TIME ZONE 'Asia/Kolkata'");
        let stored = run(&cassie, &session, "SELECT at FROM readings WHERE id = 3");

        // Act
        let answered = answers(&cassie, &session, &local_hour);
        let value = run(&cassie, &session, ranged);

        // Assert
        assert_eq!(answered, expected(&local_hour));
        // The text of a value follows the zone of the session, a stored text does not.
        assert_eq!(value, stored);
    }
}
