//! A statement reserves the sequence values that it needs together, and the
//! values stay unique (#2049).

#[cfg(feature = "replay-benchmark-observation")]
use crate::support_pgwire as wire;
use crate::support_sql as support;
use crate::support_wire_sessions::with_wire_fixture;
#[cfg(feature = "replay-benchmark-observation")]
use crate::support_wire_sessions::{Rows, WireFixture, WireSession};
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use std::collections::BTreeSet;
#[cfg(feature = "replay-benchmark-observation")]
use std::fmt::Write as _;

#[cfg(feature = "replay-benchmark-observation")]
const ROWS: u64 = 1_000;
#[cfg(feature = "replay-benchmark-observation")]
/// Storage writes that a statement may add for its sequence. One for each
/// value would add `ROWS`.
const ALLOWANCE: u64 = 100;
#[cfg(feature = "replay-benchmark-observation")]
const TABLES: [&str; 2] = [
    "CREATE TABLE plain (id INT NOT NULL, v INT)",
    "CREATE TABLE generated (id SERIAL, v INT)",
];

#[cfg(feature = "replay-benchmark-observation")]
/// The sequence number of the storage engine, which every write advances.
fn storage_position(fixture: &WireFixture) -> u64 {
    fixture
        .cassie
        .midge
        .native_durability_metrics()
        .expect("storage metrics")
        .current_sequence
}

#[cfg(feature = "replay-benchmark-observation")]
/// How far the storage engine advances while the frames run.
async fn advance(fixture: &WireFixture, session: &mut WireSession, frames: Vec<Vec<u8>>) -> u64 {
    let before = storage_position(fixture);
    let answer = session.exchange(frames).await;
    assert_eq!(wire::error_code(&answer), None, "bulk statement");
    storage_position(fixture) - before
}

#[cfg(feature = "replay-benchmark-observation")]
/// Runs the statement for the plain table and for the generated one.
fn advances(plain: Vec<Vec<u8>>, generated: Vec<Vec<u8>>) -> (u64, u64, Rows) {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in TABLES {
            session.rows(sql).await;
        }
        let plain = advance(&fixture, &mut session, plain).await;
        let generated = advance(&fixture, &mut session, generated).await;
        let stored = session
            .rows("SELECT count(*), count(DISTINCT id) FROM generated")
            .await;
        (plain, generated, stored)
    })
}

#[cfg(feature = "replay-benchmark-observation")]
fn every_row_has_its_value() -> Rows {
    vec![vec![Some(ROWS.to_string()), Some(ROWS.to_string())]]
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #2049.
#[test]
fn should_commit_the_sequence_a_bounded_number_of_times_for_an_insert() {
    // Arrange
    let plain = vec![wire::simple_query_frame(
        "INSERT INTO plain (id, v) SELECT i, i FROM generate_series(1, 1000) AS g(i)",
    )];
    let generated = vec![wire::simple_query_frame(
        "INSERT INTO generated (v) SELECT i FROM generate_series(1, 1000) AS g(i)",
    )];

    // Act
    let (plain, generated, stored) = advances(plain, generated);

    // Assert
    assert!(plain > 0, "the insert writes to storage");
    assert!(
        generated <= plain + ALLOWANCE,
        "plain insert advanced {plain}, generated insert advanced {generated}"
    );
    assert_eq!(stored, every_row_has_its_value());
}

#[cfg(feature = "replay-benchmark-observation")]
/// Refs #2049.
#[test]
fn should_commit_the_sequence_a_bounded_number_of_times_for_a_copy() {
    // Arrange
    let (mut pairs, mut values) = (String::new(), String::new());
    for i in 1..=ROWS {
        writeln!(pairs, "{i}\t{i}").expect("line");
        writeln!(values, "{i}").expect("line");
    }
    let copy = |sql: &str, data: &str| {
        vec![
            wire::simple_query_frame(sql),
            wire::copy_data_frame(data.as_bytes()),
            wire::copy_done_frame(),
        ]
    };
    let plain = copy("COPY plain (id, v) FROM STDIN", &pairs);
    let generated = copy("COPY generated (v) FROM STDIN", &values);

    // Act
    let (plain, generated, stored) = advances(plain, generated);

    // Assert
    assert!(plain > 0, "the copy writes to storage");
    assert!(
        generated <= plain + ALLOWANCE,
        "plain copy advanced {plain}, generated copy advanced {generated}"
    );
    assert_eq!(stored, every_row_has_its_value());
}

/// Refs #2049. Gaps are allowed, so only the order and the uniqueness of the
/// values are pinned.
#[test]
fn should_keep_values_unique_across_sessions_as_well_as_rollback() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut first = fixture.connect().await;
        let mut second = fixture.connect().await;
        first.rows("CREATE TABLE g (id SERIAL, v INT)").await;
        let insert = "INSERT INTO g (v) VALUES (1) RETURNING id";

        // Act
        first.rows("BEGIN").await;
        let rolled_back = first.rows(insert).await;
        let beside = second.rows(insert).await;
        first.rows("ROLLBACK").await;
        let after = first.rows(insert).await;
        let later = second.rows(insert).await;
        let first_current = first.rows("SELECT currval('g_id_seq'), lastval()").await;
        let second_current = second.rows("SELECT currval('g_id_seq'), lastval()").await;

        // Assert
        let drawn = [&rolled_back, &beside, &after, &later].map(|rows| {
            rows[0][0]
                .as_deref()
                .and_then(|id| id.parse::<i64>().ok())
                .expect("an id")
        });
        assert_eq!(BTreeSet::from(drawn).len(), 4, "{drawn:?}");
        assert!(drawn[2] > drawn[0] && drawn[3] > drawn[1], "{drawn:?}");
        assert_eq!(
            first_current,
            vec![vec![after[0][0].clone(), after[0][0].clone()]]
        );
        assert_eq!(
            second_current,
            vec![vec![later[0][0].clone(), later[0][0].clone()]]
        );
    });
}

fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = support::new_local_cassie(path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn drawn(cassie: &Cassie, session: &CassieSession) -> i64 {
    let result = cassie
        .execute_sql(session, "INSERT INTO g (v) VALUES (1) RETURNING id", vec![])
        .expect("insert");
    match result.rows()[0][0].clone() {
        Value::Int64(id) => id,
        other => panic!("an id, not {other:?}"),
    }
}

/// Refs #2049.
#[test]
fn should_not_hand_out_a_value_again_after_a_restart() {
    // Arrange
    let path = support::data_dir("sequence-blocks-restart");
    let (cassie, session) = open(&path);
    cassie
        .execute_sql(&session, "CREATE TABLE g (id SERIAL, v INT)", vec![])
        .expect("table");
    let before = [drawn(&cassie, &session), drawn(&cassie, &session)];
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let after = drawn(&cassie, &session);

    // Assert
    assert!(
        before[0] < before[1] && before[1] < after,
        "{before:?} {after}"
    );
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
