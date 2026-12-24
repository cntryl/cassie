//! Which column a sequence belongs to over the wire, where an unqualified table
//! of the default database names its sequence without a schema (#2174). Values
//! and codes are PostgreSQL 18.6's.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

/// A `SERIAL` column declared with its table, and one added later.
const SERIALS: [&[&str]; 2] = [
    &["CREATE TABLE a (id SERIAL, t INT)"],
    &[
        "CREATE TABLE a (t INT)",
        "ALTER TABLE a ADD COLUMN id SERIAL",
    ],
];

/// `"ok"`, or the SQLSTATE that `sql` fails with.
async fn outcome(session: &mut WireSession, sql: &str) -> String {
    wire::error_code(&session.frames(sql).await).unwrap_or_else(|| "ok".to_owned())
}

async fn outcomes(session: &mut WireSession, statements: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for sql in statements {
        found.push(outcome(session, sql).await);
    }
    found
}

async fn run(session: &mut WireSession, statements: &[&str]) {
    for sql in statements {
        session.rows(sql).await;
    }
}

fn value(value: &str) -> Rows {
    vec![vec![Some(value.to_owned())]]
}

#[test]
fn should_keep_a_detached_sequence_when_its_column_goes() {
    let removals = ["DROP TABLE a", "ALTER TABLE a DROP COLUMN id"];
    for setup in SERIALS {
        for removal in removals {
            // Arrange
            let detached = [
                "INSERT INTO a (t) VALUES (1)",
                "ALTER SEQUENCE a_id_seq OWNED BY NONE",
            ];

            // Act
            let (owner, removed, next) = with_wire_fixture(|fixture| async move {
                let mut session = fixture.connect().await;
                run(&mut session, setup).await;
                run(&mut session, &detached).await;
                (
                    session
                        .rows("SELECT pg_get_serial_sequence('a', 'id')")
                        .await,
                    outcome(&mut session, removal).await,
                    outcome(&mut session, "SELECT nextval('a_id_seq')").await,
                )
            });

            // Assert
            assert_eq!(owner, vec![vec![None]], "{setup:?}: {removal}");
            assert_eq!([removed, next], ["ok", "ok"], "{setup:?}: {removal}");
        }
    }
}

#[test]
fn should_keep_a_sequence_until_its_new_owner_goes() {
    for setup in SERIALS {
        // Arrange
        let moved = [
            "CREATE TABLE d (id INT)",
            "ALTER SEQUENCE a_id_seq OWNED BY d.id",
        ];

        // Act
        let states = with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            run(&mut session, setup).await;
            run(&mut session, &moved).await;
            outcomes(
                &mut session,
                &[
                    "DROP TABLE a",
                    "SELECT nextval('a_id_seq')",
                    "DROP TABLE d",
                    "SELECT nextval('a_id_seq')",
                ],
            )
            .await
        });

        // Assert
        assert_eq!(states, ["ok", "ok", "ok", "42P01"], "{setup:?}");
    }
}

#[test]
fn should_refuse_to_take_an_identity_sequence_from_its_column() {
    // Arrange
    let setup = [
        "CREATE TABLE i (id INT GENERATED ALWAYS AS IDENTITY, t INT)",
        "CREATE TABLE d (id INT)",
    ];

    // Act
    let states = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        run(&mut session, &setup).await;
        outcomes(
            &mut session,
            &[
                "ALTER SEQUENCE i_id_seq OWNED BY NONE",
                "ALTER SEQUENCE i_id_seq OWNED BY d.id",
                "DROP TABLE i",
                "SELECT nextval('i_id_seq')",
            ],
        )
        .await
    });

    // Assert
    assert_eq!(states, ["0A000", "0A000", "ok", "42P01"]);
}

#[test]
fn should_refuse_to_drop_a_table_whose_sequence_another_default_uses() {
    for setup in SERIALS {
        // Arrange
        let user = "CREATE TABLE k (id INT DEFAULT nextval('a_id_seq'), t INT)";

        // Act
        let (dropped, numbered) = with_wire_fixture(|fixture| async move {
            let mut session = fixture.connect().await;
            run(&mut session, setup).await;
            session.rows(user).await;
            (
                outcome(&mut session, "DROP TABLE a").await,
                session
                    .rows("INSERT INTO k (t) VALUES (1) RETURNING id")
                    .await,
            )
        });

        // Assert
        assert_eq!(dropped, "2BP01", "{setup:?}");
        assert_eq!(numbered, value("1"), "{setup:?}");
    }
}

#[test]
fn should_keep_the_sequence_of_a_namesake_in_another_schema() {
    // Arrange
    let setup = [
        "CREATE SCHEMA aux",
        "CREATE TABLE g (id SERIAL, t INT)",
        "CREATE TABLE aux.g (id SERIAL, t INT)",
        "CREATE TABLE m (id SERIAL, t INT)",
        "CREATE SEQUENCE aux.m_id_seq",
    ];
    let removals = [
        "DROP TABLE aux.g",
        "CREATE TABLE aux.g (id SERIAL, t INT)",
        "DROP TABLE aux.g CASCADE",
        "DROP SEQUENCE aux.m_id_seq",
        "CREATE TABLE aux.g (id SERIAL, t INT)",
        "INSERT INTO g (t) VALUES (1)",
        "INSERT INTO m (t) VALUES (1)",
        "DROP TABLE g",
        "SELECT nextval('aux.g_id_seq')",
        "INSERT INTO aux.g (t) VALUES (1)",
    ];

    // Act
    let (states, numbers) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        run(&mut session, &setup).await;
        (
            outcomes(&mut session, &removals).await,
            session
                .rows("SELECT m.id, g.id FROM m CROSS JOIN aux.g AS g")
                .await,
        )
    });

    // Assert
    assert_eq!(states, ["ok"; 10]);
    assert_eq!(
        numbers,
        vec![vec![Some("1".to_owned()), Some("2".to_owned())]]
    );
}
