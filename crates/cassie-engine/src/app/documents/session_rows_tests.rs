//! Statements that find rows through an index read those rows in batches.

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_storage::adapter::documents::take_row_read_calls_for_test;

const ROWS: usize = 512;
const GROUP_ROWS: usize = 64;

struct Fixture {
    cassie: Cassie,
    path: std::path::PathBuf,
}

impl Fixture {
    /// Groups of neighboring rows, with an index on the group. They are on
    /// disk because Midge reads the keys of a batch one by one in memory mode.
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("cassie-row-batch-{}", uuid::Uuid::new_v4()));
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled =
            crate::config::ExecutionResultCacheEnabled::disabled();
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("local fixture");
        cassie.startup().expect("start fixture");
        let fixture = Self { cassie, path };
        let session = fixture.session();
        fixture.run(&session, "CREATE TABLE batched (n INT, grp INT, body TEXT)");
        fixture.run(&session, "CREATE INDEX batched_grp ON batched (grp)");
        let body = "x".repeat(200);
        let rows = (0..ROWS)
            .map(|n| format!("({n},{},'{body}')", n / GROUP_ROWS))
            .collect::<Vec<_>>()
            .join(",");
        fixture.run(&session, &format!("INSERT INTO batched VALUES {rows}"));
        fixture
            .cassie
            .midge
            .flush_data_family_for_collection("batched")
            .expect("move the rows to disk");
        fixture
    }

    fn session(&self) -> CassieSession {
        self.cassie.create_session("postgres", None)
    }

    fn run(&self, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }

    fn numbers(&self, session: &CassieSession, sql: &str) -> Vec<String> {
        let mut numbers = self
            .run(session, sql)
            .iter()
            .map(|row| format!("{:?}", row[0]))
            .collect::<Vec<_>>();
        numbers.sort();
        numbers
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cassie.shutdown();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn numbers(range: impl Iterator<Item = usize>) -> Vec<String> {
    let mut numbers = range
        .map(|n| {
            format!(
                "{:?}",
                Value::Int64(i64::try_from(n).expect("small number"))
            )
        })
        .collect::<Vec<_>>();
    numbers.sort();
    numbers
}

#[test]
fn should_read_the_rows_of_an_index_range_in_batches() {
    // Arrange
    let fixture = Fixture::new();
    let session = fixture.session();
    let _setup = take_row_read_calls_for_test();

    // Act
    let found = fixture.numbers(&session, "SELECT n, body FROM batched WHERE grp = 3");
    let calls = take_row_read_calls_for_test();

    // Assert
    assert_eq!(found, numbers(3 * GROUP_ROWS..4 * GROUP_ROWS));
    assert!(
        (1..=4).contains(&calls),
        "{calls} calls for {GROUP_ROWS} rows"
    );
}

#[test]
fn should_find_the_rows_of_a_keyed_write_in_batches() {
    // Arrange
    let fixture = Fixture::new();
    let session = fixture.session();
    for sql in [
        "DELETE FROM batched WHERE grp = 5 AND n < 0",
        "UPDATE batched SET body = 'new' WHERE grp = 5 AND n < 0",
    ] {
        fixture.run(&session, "BEGIN");
        let _setup = take_row_read_calls_for_test();

        // Act
        fixture.run(&session, sql);
        let calls = take_row_read_calls_for_test();

        // Assert
        fixture.run(&session, "ROLLBACK");
        assert!(
            (1..=4).contains(&calls),
            "{sql}: {calls} calls for {GROUP_ROWS} rows"
        );
    }
}

#[test]
fn should_overlay_staged_changes_on_a_batch() {
    // Arrange
    let fixture = Fixture::new();
    let session = fixture.session();
    let other = fixture.session();
    for sql in [
        "BEGIN",
        "DELETE FROM batched WHERE n = 130",
        "UPDATE batched SET body = 'staged' WHERE n = 131 OR n = 190",
        "UPDATE batched SET grp = 7 WHERE n = 132",
        "INSERT INTO batched VALUES (1000, 2, 'staged')",
    ] {
        fixture.run(&session, sql);
    }

    // Act
    let own = fixture.numbers(&session, "SELECT n, body FROM batched WHERE grp = 2");
    let staged = fixture.numbers(
        &session,
        "SELECT n, body FROM batched WHERE grp = 2 AND body = 'staged'",
    );
    let committed = fixture.numbers(&other, "SELECT n, body FROM batched WHERE grp = 2");
    fixture.run(
        &session,
        "UPDATE batched SET body = 'again' WHERE grp = 2 AND body = 'staged'",
    );
    fixture.run(&session, "COMMIT");
    let updated = fixture.numbers(
        &other,
        "SELECT n, body FROM batched WHERE grp = 2 AND body = 'again'",
    );

    // Assert
    let expected = numbers(
        (128..192)
            .filter(|n| *n != 130 && *n != 132)
            .chain(std::iter::once(1000)),
    );
    assert_eq!(own, expected);
    assert_eq!(staged, numbers([131, 190, 1000].into_iter()));
    assert_eq!(committed, numbers(128..192));
    assert_eq!(updated, staged);
}

#[test]
fn should_return_only_new_rows_after_a_truncate() {
    // Arrange
    let fixture = Fixture::new();
    let session = fixture.session();
    for sql in [
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
        "SELECT count(*) FROM batched",
        "TRUNCATE batched",
        "INSERT INTO batched VALUES (1, 3, 'new'), (2, 3, 'new')",
    ] {
        fixture.run(&session, sql);
    }

    // Act
    let found = fixture.numbers(&session, "SELECT n, body FROM batched WHERE grp = 3");

    // Assert
    assert_eq!(found, numbers(1..3));
}
