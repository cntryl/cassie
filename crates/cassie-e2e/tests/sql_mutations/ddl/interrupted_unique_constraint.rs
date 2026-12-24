//! `ADD CONSTRAINT ... UNIQUE` that ends early leaves nothing behind, and one
//! that has taken effect reports success (#2217).

use std::collections::BTreeSet;

use cassie::app::Cassie;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_storage::adapter::{Midge, StorageFamily};
use cassie_storage::StorageError;

use crate::support_sql as support;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 2] = [
    "CREATE TABLE u (id INT, code TEXT)",
    "INSERT INTO u VALUES (1, 'a'), (2, 'b')",
];
const ADD: &str = "ALTER TABLE u ADD CONSTRAINT u_code UNIQUE (code)";
const DUPLICATE: &str = "INSERT INTO u VALUES (3, 'a')";
const INDEXES: &str = "SELECT indexname FROM pg_catalog.pg_indexes WHERE tablename = 'u'";

/// The two places where the statement can end: while its index is built, and
/// while the values of its rows are reserved.
const STEPS: [fn(StorageError); 2] = [fail_the_index_build, fail_the_reservations];

fn fail_the_index_build(error: StorageError) {
    Midge::observe_next_index_build_for_test(move || Err(error));
}

fn fail_the_reservations(error: StorageError) {
    Midge::observe_next_unique_backfill_for_test(move || Err(error));
}

/// What a cancel request, a timeout and a memory refusal end a statement with,
/// and the SQLSTATE of each.
fn interruptions() -> [(StorageError, &'static str); 3] {
    [
        (StorageError::QueryCanceled, "57014"),
        (StorageError::DeadlineExceeded, "57014"),
        (
            StorageError::ResourceLimit("query memory budget".to_owned()),
            "54000",
        ),
    ]
}

/// `"ok"`, or the SQLSTATE that `sql` fails with.
fn outcome(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(_) => "ok".to_owned(),
        Err(error) => error.sql_state().to_owned(),
    }
}

fn data_keys(cassie: &Cassie) -> BTreeSet<Vec<u8>> {
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &[])
        .expect("scan the data")
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

#[test]
fn should_leave_the_table_as_it_was_when_a_unique_constraint_is_interrupted() {
    // Arrange
    let interrupted = |end: &fn(StorageError), error: StorageError, state: &str| {
        let fixture = sql_fixture("interrupted-unique", &SETUP);
        let before = data_keys(&fixture.cassie);
        end(error);
        let failed = outcome(&fixture, ADD);
        let kept = data_keys(&fixture.cassie).difference(&before).count();
        let indexes = fixture.rows(INDEXES).len();
        let duplicate = outcome(&fixture, DUPLICATE);
        (failed == state, kept, indexes, duplicate)
    };

    // Act
    let results: Vec<_> = STEPS
        .iter()
        .flat_map(|end| interruptions().map(|(error, state)| interrupted(end, error, state)))
        .collect();

    // Assert
    assert_eq!(results, vec![(true, 0, 0, "ok".to_owned()); 6]);
}

#[test]
fn should_add_the_unique_constraint_when_it_runs_again() {
    // Arrange
    let added_again = |end: &fn(StorageError)| {
        let fixture = sql_fixture("unique-again", &SETUP);
        end(StorageError::QueryCanceled);
        let _ = outcome(&fixture, ADD);
        let again = outcome(&fixture, ADD);
        let duplicate = outcome(&fixture, DUPLICATE);
        (again, duplicate, fixture.rows(INDEXES).len())
    };

    // Act
    let results: Vec<_> = STEPS.iter().map(added_again).collect();

    // Assert
    assert_eq!(results, vec![("ok".to_owned(), "23505".to_owned(), 1); 2]);
}

#[test]
fn should_find_nothing_to_finish_when_it_starts_after_an_interrupted_unique_constraint() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("interrupted-unique-restart");
    let open = || {
        let cassie = Cassie::new_with_data_dir(&path).expect("open Cassie");
        cassie.startup().expect("start Cassie");
        cassie
    };
    let cassie = open();
    let session = cassie.create_session("tester", None);
    for sql in SETUP {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    fail_the_reservations(StorageError::QueryCanceled);
    assert!(cassie.execute_sql(&session, ADD, vec![]).is_err());
    drop(session);
    drop(cassie);

    // Act
    let cassie = open();
    let session = cassie.create_session("tester", None);
    let indexes = cassie
        .execute_sql(&session, INDEXES, vec![])
        .expect("list the indexes")
        .rows()
        .len();
    let duplicate = cassie.execute_sql(&session, DUPLICATE, vec![]).is_ok();

    // Assert
    assert_eq!((indexes, duplicate), (0, true));
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn should_report_success_when_a_cancel_arrives_after_the_constraint_is_saved() {
    // Arrange
    let fixture = sql_fixture("unique-canceled-late", &SETUP);
    let cancellation = QueryCancellationHandle::new();
    let canceled = cancellation.clone();
    Midge::observe_next_unique_publication_for_test(move || canceled.cancel());

    // Act
    let added = fixture
        .cassie
        .execute_sql_with_cancellation(&fixture.session, ADD, vec![], &cancellation)
        .map(|_| ())
        .map_err(|error| error.sql_state());

    // Assert
    assert_eq!(added, Ok(()));
    assert_eq!(outcome(&fixture, DUPLICATE), "23505");
}
