//! Open issues of clients that need more than one statement's answer: messages
//! on the wire, two sessions, or a restart.

use crate::support_pgwire as wire;
use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use std::time::Duration;
use tokio::net::TcpStream;

use crate::support_sql_fixture::{sql_fixture, sql_fixture_with_config};

const HANG_GUARD: Duration = Duration::from_secs(20);

/// Sends each message over one connection and returns each answer through
/// `ReadyForQuery`.
fn answers(messages: Vec<Vec<Vec<u8>>>) -> Vec<Vec<(u8, Vec<u8>)>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("client runtime");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    let answers = runtime.block_on(async {
        let server = wire::spawn_server(cassie).await;
        let socket = TcpStream::connect(server.addr).await.expect("connect");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup(&mut reader, &mut writer).await;
        let mut answers = Vec::new();
        for frames in messages {
            wire::write_frames(&mut writer, frames).await;
            answers.push(wire::read_frames_until_ready_within(&mut reader, HANG_GUARD).await);
        }
        answers
    });
    runtime.shutdown_background();
    answers
}

fn query(sql: &str) -> Vec<Vec<u8>> {
    vec![wire::simple_query_frame(sql)]
}

fn text(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<String> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .iter()
        .map(|row| match &row[0] {
            Value::String(value) => value.clone(),
            Value::Int64(value) => value.to_string(),
            Value::Bool(value) => value.to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

/// Refs #2525. Delivery or a refusal that names the statement.
#[test]
fn should_deliver_a_notification_or_refuse_listen_by_name() {
    // Arrange
    let messages = vec![
        query("LISTEN ch"),
        query("NOTIFY ch, 'x'"),
        query("SELECT 1"),
    ];

    // Act
    let answers = answers(messages);

    // Assert
    let refusal = answers[0]
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .map(|(_, payload)| wire::parse_error_fields(payload));
    match refusal {
        Some(fields) => assert!(
            fields
                .iter()
                .any(|(field, value)| *field == 'M' && value.to_uppercase().contains("LISTEN")),
            "{fields:?}"
        ),
        None => assert!(
            answers.iter().flatten().any(|(tag, _)| *tag == b'A'),
            "LISTEN was accepted, but no notification arrived"
        ),
    }
}

/// Refs #2525.
#[test]
fn should_accept_notify_or_refuse_it_by_name() {
    // Arrange
    let fixture = sql_fixture("notify-named", &[]);

    // Act
    let outcomes = [
        ("NOTIFY ch", "NOTIFY"),
        ("SELECT pg_notify('ch', 'y')", "PG_NOTIFY"),
    ]
    .map(|(statement, name)| (fixture.execute(statement).err(), name));

    // Assert
    for (error, name) in outcomes {
        if let Some(error) = error {
            let message = error.to_string();
            assert!(message.to_uppercase().contains(name), "{message}");
        }
    }
}

/// Refs #2475. A refusal names the clause.
#[test]
fn should_name_the_row_locking_clause_that_it_refuses() {
    // Arrange
    let fixture = sql_fixture("locking-clause", &["CREATE TABLE fu (id INT PRIMARY KEY)"]);

    // Act
    let outcomes = [
        ("FOR UPDATE", "SELECT id FROM fu FOR UPDATE"),
        ("FOR SHARE", "SELECT id FROM fu FOR SHARE"),
    ]
    .map(|(clause, statement)| (fixture.execute(statement).err(), clause));

    // Assert
    for (error, clause) in outcomes {
        if let Some(error) = error {
            let message = error.to_string();
            assert_eq!(error.sql_state(), "0A000", "{message}");
            assert!(message.contains(clause), "{message}");
        }
    }
}

/// Refs #2515. The lock works, or is refused with `0A000`.
#[test]
fn should_hold_an_advisory_lock_or_refuse_it() {
    // Arrange
    let fixture = sql_fixture("advisory-lock", &[]);
    let (cassie, owner) = (&fixture.cassie, &fixture.session);
    let other = cassie.create_session("root", None);

    // Act
    let locked = fixture.execute("SELECT pg_advisory_lock(1)");

    // Assert
    match locked {
        Ok(_) => {
            let tried = "SELECT pg_try_advisory_lock(1)";
            assert_eq!(text(cassie, &other, tried), ["false"]);
            assert_eq!(
                text(cassie, owner, "SELECT pg_advisory_unlock(1)"),
                ["true"]
            );
            assert_eq!(text(cassie, &other, tried), ["true"]);
        }
        Err(error) => assert_eq!(error.sql_state(), "0A000", "{error}"),
    }
}

/// Refs #2547. A lock that cannot be honored is refused by name.
#[test]
fn should_block_writers_or_refuse_a_share_row_exclusive_lock() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    // Ends the writer that waits for the lock. No right answer depends on its length.
    config.limits.query_timeout_ms = 2_000;
    let fixture = sql_fixture_with_config("share-row-lock", &["CREATE TABLE a (id INT)"], config);
    let (cassie, owner) = (&fixture.cassie, &fixture.session);
    let writer = cassie.create_session("root", None);
    cassie.execute_sql(owner, "BEGIN", vec![]).expect("begin");

    // Act
    let locked = fixture.execute("LOCK TABLE a IN SHARE ROW EXCLUSIVE MODE");

    // Assert
    match locked {
        Ok(_) => assert!(
            cassie
                .execute_sql(&writer, "INSERT INTO a VALUES (1)", vec![])
                .is_err(),
            "the lock was accepted, but another session wrote to the table"
        ),
        Err(error) => {
            let message = error.to_string();
            assert!(message.contains("LOCK"), "{message}");
        }
    }
}

/// Refs #2556.
#[test]
fn should_change_xmin_with_every_update_of_a_row() {
    // Arrange
    let fixture = sql_fixture(
        "xmin-token",
        &[
            "CREATE TABLE m (id INT PRIMARY KEY, v INT)",
            "INSERT INTO m VALUES (1, 1)",
        ],
    );
    let (cassie, session) = (&fixture.cassie, &fixture.session);
    let token = || text(cassie, session, "SELECT xmin::text FROM m").remove(0);
    let old = token();
    text(
        cassie,
        session,
        "UPDATE m SET v = 2 WHERE id = 1 RETURNING v",
    );

    // Act
    let new = token();
    let stale = format!("UPDATE m SET v = 3 WHERE xmin = '{old}'");
    fixture.execute(&stale).expect("update with the old token");
    let after_stale = text(cassie, session, "SELECT v FROM m");
    let current = format!("UPDATE m SET v = 4 WHERE xmin = '{new}'");
    fixture
        .execute(&current)
        .expect("update with the new token");

    // Assert
    assert_ne!(old, new);
    assert_eq!(after_stale, ["2"]);
    assert_eq!(text(cassie, session, "SELECT v FROM m"), ["4"]);
}

/// Refs #2559. Refused, or serializable: a weaker level must not be used silently.
#[test]
fn should_not_commit_both_sides_of_a_write_skew_in_serializable() {
    // Arrange
    let fixture = sql_fixture(
        "write-skew",
        &[
            "CREATE TABLE on_call (id INT PRIMARY KEY, active BOOLEAN)",
            "INSERT INTO on_call VALUES (1, TRUE), (2, TRUE)",
        ],
    );
    let (cassie, first) = (&fixture.cassie, &fixture.session);
    let second = cassie.create_session("root", None);

    // Act
    let begun = fixture.execute("BEGIN ISOLATION LEVEL SERIALIZABLE");

    // Assert
    if let Err(error) = begun {
        assert_eq!(error.sql_state(), "0A000", "{error}");
        return;
    }
    text(cassie, &second, "BEGIN ISOLATION LEVEL SERIALIZABLE");
    let count = "SELECT count(*) FROM on_call WHERE active";
    assert_eq!(text(cassie, first, count), ["2"]);
    assert_eq!(text(cassie, &second, count), ["2"]);
    let results = [(first, 1), (&second, 2)].map(|(session, id)| {
        let update = format!("UPDATE on_call SET active = FALSE WHERE id = {id}");
        cassie.execute_sql(session, &update, vec![]).map(|_| ())
    });
    let commits = [first, &second].map(|session| cassie.execute_sql(session, "COMMIT", vec![]));
    let refused = results.iter().any(Result::is_err) || commits.iter().any(Result::is_err);
    assert!(refused, "both sides of the write skew committed");
}

/// Refs #2585.
#[test]
fn should_keep_no_temporary_table_after_a_restart() {
    // Arrange
    let path = crate::support_sql::data_dir("temporary-restart");
    let open = || {
        let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
        let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("local server");
        cassie.startup().expect("server startup");
        cassie
    };
    {
        let cassie = open();
        let session = cassie.create_session("root", None);
        text(&cassie, &session, "CREATE TEMP TABLE left_behind (id INT)");
    }

    // Act
    let cassie = open();
    let session = cassie.create_session("root", None);
    let left = text(
        &cassie,
        &session,
        "SELECT count(*) FROM pg_class WHERE relname = 'left_behind'",
    );

    // Assert
    assert_eq!(left, ["0"]);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2596.
#[test]
fn should_send_the_table_as_well_as_column_number_of_each_plain_column() {
    // Arrange
    let messages = vec![
        query("CREATE TABLE rd (id INT PRIMARY KEY, s TEXT)"),
        query("SELECT oid FROM pg_class WHERE relname = 'rd'"),
        query("SELECT id, s, id + 1 AS e FROM rd"),
        query("SELECT r.s FROM rd r"),
    ];

    // Act
    let answers = answers(messages);

    // Assert
    let table = wire::data_rows(&answers[1])[0][0]
        .as_ref()
        .expect("table oid")
        .parse::<i32>()
        .expect("numeric oid");
    let sources = [2, 3].map(|answer: usize| {
        answers[answer]
            .iter()
            .filter(|(tag, _)| *tag == b'T')
            .flat_map(|(_, payload)| wire::parse_row_description(payload))
            .map(|column| (column.table_oid, column.attr_num))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        sources,
        [vec![(table, 1), (table, 2), (0, 0)], vec![(table, 2)]]
    );
}

/// Refs #2596. `PostgreSQL` follows a column through a subquery, a WITH query
/// and a join, and numbers it past a dropped column.
#[test]
fn should_follow_a_column_to_its_table_through_the_sources_of_a_query() {
    // Arrange
    let messages = vec![
        query("CREATE TABLE ro (id INT PRIMARY KEY, gone INT, s TEXT)"),
        query("ALTER TABLE ro DROP COLUMN gone"),
        query("SELECT * FROM (SELECT s AS t, id FROM ro) q"),
        query("WITH w AS (SELECT s FROM ro) SELECT s, upper(s) FROM w"),
        query("SELECT a.*, b.s FROM ro a JOIN ro b ON a.id = b.id"),
        query("SELECT s FROM ro UNION SELECT s FROM ro"),
        query("INSERT INTO ro VALUES (1, 'x') RETURNING s, id + 1"),
        query("SELECT s AS id, q.id AS s FROM (SELECT id AS s, s AS id FROM ro) q"),
    ];

    // Act
    let answers = answers(messages);

    // Assert
    let numbers = (2..8)
        .map(|answer: usize| {
            answers[answer]
                .iter()
                .filter(|(tag, _)| *tag == b'T')
                .flat_map(|(_, payload)| wire::parse_row_description(payload))
                .map(|column| (column.table_oid > 0, column.attr_num))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        numbers,
        [
            vec![(true, 3), (true, 1)],
            vec![(true, 3), (false, 0)],
            vec![(true, 1), (true, 3), (true, 3)],
            vec![(false, 0)],
            vec![(true, 3), (false, 0)],
            vec![(true, 1), (true, 3)],
        ]
    );
}
