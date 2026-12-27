//! A backup of a database that is written while the image streams.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn count(cassie: &Cassie, session: &CassieSession, table: &str) -> i64 {
    run(cassie, session, &format!("SELECT count(*) FROM {table}"))[0][0]
        .as_i64()
        .expect("count")
}

/// Refs #2100.
#[test]
fn should_back_up_one_committed_state_while_the_database_is_written() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    let session = cassie.create_session("tester", None);
    let padding = "x".repeat(2_048);
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, padding TEXT)".to_owned(),
        "CREATE TABLE u (id INT PRIMARY KEY)".to_owned(),
        format!("INSERT INTO t SELECT i, '{padding}' FROM generate_series(1, 300) AS g(i)"),
    ] {
        run(&cassie, &session, &sql);
    }
    let mut backup = cassie
        .begin_database_backup("postgres")
        .expect("begin the backup");
    let mut image = backup
        .next_chunk()
        .expect("first chunk")
        .expect("image bytes");
    let writer = cassie.create_session("tester", None);
    let mut committed = 0;

    // Act
    let finished = loop {
        let id = 301 + committed;
        run(&cassie, &writer, "BEGIN");
        run(
            &cassie,
            &writer,
            &format!("INSERT INTO t VALUES ({id}, 'late')"),
        );
        run(&cassie, &writer, &format!("INSERT INTO u VALUES ({id})"));
        run(&cassie, &writer, "COMMIT");
        committed += 1;
        match backup.next_chunk() {
            Ok(Some(chunk)) => image.extend_from_slice(&chunk),
            Ok(None) => break Ok(()),
            Err(error) => break Err(error.to_string()),
        }
    };

    // Assert
    assert_eq!(finished, Ok(()));
    assert!(committed > 1);
    assert_eq!(count(&cassie, &writer, "t"), 300 + committed);
    assert_eq!(count(&cassie, &writer, "u"), committed);
    let mut restore = cassie
        .begin_database_restore("copy")
        .expect("begin the restore");
    restore.push_chunk(&image).expect("image");
    restore.finish().expect("publish the restore");
    let copy = cassie.create_session("root", Some("copy".to_owned()));
    let late = count(&cassie, &copy, "u");
    assert_eq!(late, 0, "the snapshot was acquired before the first write");
    assert_eq!(
        count(&cassie, &copy, "t"),
        300 + late,
        "one committed state"
    );
}
