//! `SET LOCAL` changes to the schema search path end with their transaction.

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("path_owner", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, statements: &[&str]) {
    for statement in statements {
        cassie
            .execute_sql(session, statement, Vec::new())
            .unwrap_or_else(|error| panic!("{statement} failed: {error}"));
    }
}

#[test]
fn should_restore_search_path_after_set_local_at_commit() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, &["SET search_path = first", "BEGIN"]);

    // Act
    run(&cassie, &session, &["SET LOCAL search_path = tenant"]);
    let inside = session.search_path();
    run(&cassie, &session, &["COMMIT"]);

    // Assert
    assert_eq!(inside, ["tenant"]);
    assert_eq!(session.search_path(), ["first"]);
}

#[test]
fn should_keep_a_plain_search_path_set_around_set_local() {
    // Arrange
    let orders: [&[&str]; 2] = [
        &["SET search_path = kept", "SET LOCAL search_path = tenant"],
        &["SET LOCAL search_path = tenant", "SET search_path = kept"],
    ];

    // Act
    let paths = orders.map(|statements| {
        let (cassie, session) = fixture();
        run(&cassie, &session, &["BEGIN"]);
        run(&cassie, &session, statements);
        run(&cassie, &session, &["COMMIT"]);
        session.search_path()
    });

    // Assert
    assert_eq!(paths, [["kept"], ["kept"]]);
}

#[test]
fn should_restore_the_savepoint_record_of_a_plain_search_path_set() {
    // Arrange
    let (cassie, session) = fixture();
    run(
        &cassie,
        &session,
        &["SET search_path = first", "BEGIN", "SAVEPOINT before_set"],
    );

    // Act
    run(
        &cassie,
        &session,
        &[
            "SET search_path = discarded",
            "ROLLBACK TO SAVEPOINT before_set",
            "SET LOCAL search_path = tenant",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(session.search_path(), ["first"]);
}

#[test]
fn should_ignore_set_local_search_path_outside_a_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    run(&cassie, &session, &["SET search_path = first"]);

    // Act
    run(&cassie, &session, &["SET LOCAL search_path = tenant"]);

    // Assert
    assert_eq!(session.search_path(), ["first"]);
}

#[test]
fn should_restore_settings_after_set_local_to_default_at_commit() {
    // Arrange
    let (cassie, session) = fixture();
    run(
        &cassie,
        &session,
        &[
            "SET search_path = first",
            "SET application_name = 'named'",
            "BEGIN",
        ],
    );

    // Act
    run(
        &cassie,
        &session,
        &[
            "SET LOCAL search_path TO DEFAULT",
            "SET LOCAL application_name TO DEFAULT",
        ],
    );
    let inside = (
        session.search_path(),
        session.setting("application_name").expect("setting"),
    );
    run(&cassie, &session, &["COMMIT"]);

    // Assert
    assert_eq!(inside, (vec!["public".to_owned()], String::new()));
    assert_eq!(session.search_path(), ["first"]);
    assert_eq!(
        session.setting("application_name").expect("setting"),
        "named"
    );
}

#[test]
fn should_apply_set_config_to_the_search_path() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    run(
        &cassie,
        &session,
        &["SELECT set_config('search_path', 'configured', false)"],
    );

    // Assert
    assert_eq!(session.search_path(), ["configured"]);
}
