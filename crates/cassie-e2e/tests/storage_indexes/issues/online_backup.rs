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

/// Restores an image of `source` as the database `copy` and opens it.
fn copy_database(cassie: &Cassie, source: &str) -> CassieSession {
    let mut image = Vec::new();
    {
        let mut backup = cassie
            .begin_database_backup(source)
            .expect("begin the backup");
        while let Some(chunk) = backup.next_chunk().expect("read the image") {
            image.extend_from_slice(&chunk);
        }
    }
    let mut restore = cassie
        .begin_database_restore("copy")
        .expect("begin the restore");
    restore.push_chunk(&image).expect("image");
    restore.finish().expect("publish the restore");
    cassie.create_session("root", Some("copy".to_owned()))
}

/// Inserts one row and returns the number its `id` column drew.
fn draw(cassie: &Cassie, session: &CassieSession, table: &str) -> i64 {
    run(
        cassie,
        session,
        &format!("INSERT INTO {table} (v) VALUES ('new') RETURNING id"),
    )[0][0]
        .as_i64()
        .expect("drawn number")
}

/// Refs #2947
#[test]
fn should_keep_a_restored_serial_sequence_apart_from_its_source() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    let root = cassie.create_session("root", None);
    run(&cassie, &root, "CREATE DATABASE app");
    let source = cassie.create_session("root", Some("app".to_owned()));
    for sql in [
        "CREATE TABLE t (id SERIAL PRIMARY KEY, v TEXT)",
        "CREATE TABLE u (id SERIAL PRIMARY KEY, v TEXT)",
        "INSERT INTO t (v) VALUES ('a'), ('b')",
        "INSERT INTO u (v) VALUES ('a'), ('b')",
    ] {
        run(&cassie, &source, sql);
    }
    let copy = copy_database(&cassie, "app");

    // Act
    run(&cassie, &source, "DROP TABLE t");
    run(&cassie, &source, "TRUNCATE u RESTART IDENTITY");
    let after_drop = draw(&cassie, &copy, "t");
    let after_restart = draw(&cassie, &copy, "u");
    let restarted = draw(&cassie, &source, "u");

    // Assert
    assert_eq!((after_drop, after_restart, restarted), (3, 3, 1));
}

/// Refs #2947
#[test]
fn should_draw_restored_serial_values_from_the_restored_sequence() {
    // Arrange
    let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
    cassie.startup().expect("server startup");
    let source = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE t (id SERIAL PRIMARY KEY, v TEXT)",
        "CREATE TABLE u (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v TEXT)",
        "INSERT INTO t (v) VALUES ('a'), ('b')",
        "INSERT INTO u (v) VALUES ('a'), ('b')",
    ] {
        run(&cassie, &source, sql);
    }
    let copy = copy_database(&cassie, "postgres");

    for table in ["t", "u"] {
        // Act
        let in_copy = [draw(&cassie, &copy, table), draw(&cassie, &copy, table)];
        let in_source = draw(&cassie, &source, table);
        run(
            &cassie,
            &copy,
            &format!("TRUNCATE {table} RESTART IDENTITY"),
        );
        let source_after_truncate = draw(&cassie, &source, table);
        run(&cassie, &source, &format!("DROP TABLE {table}"));
        let copy_after_drop = draw(&cassie, &copy, table);

        // Assert
        assert_eq!(in_copy, [3, 4], "{table}");
        assert_eq!((in_source, source_after_truncate), (3, 4), "{table}");
        assert_eq!(copy_after_drop, 1, "{table}");
    }
}

/// Earlier versions restored the default of `t.id` and the owner of its
/// sequence with the names of the source.
///
/// Refs #2947
#[test]
fn should_give_an_earlier_restored_table_its_own_sequence_at_startup() {
    // Arrange
    let directory = crate::support_sql::data_dir("restored-sequence-repair");
    {
        let cassie = crate::support_sql::new_local_cassie(&directory).expect("open");
        cassie.startup().expect("startup");
        let source = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE t (id SERIAL PRIMARY KEY, v TEXT)",
            "INSERT INTO t (v) VALUES ('a'), ('b')",
        ] {
            run(&cassie, &source, sql);
        }
        copy_database(&cassie, "postgres");
        let mut constraints = cassie
            .midge
            .load_constraints("copy.public.t")
            .expect("stored constraints");
        for constraint in &mut constraints {
            if constraint.default_sequence.is_some() {
                constraint.default_sequence = Some("t_id_seq".to_owned());
                constraint.default_expression = Some("nextval('t_id_seq'::regclass)".to_owned());
            }
        }
        cassie
            .midge
            .save_constraints("copy.public.t", &constraints)
            .expect("store the earlier constraints");
        let mut sequence = cassie
            .midge
            .get_sequence("copy.public.t_id_seq")
            .expect("read the sequence")
            .expect("restored sequence");
        let owner = sequence.owned_by.as_mut().expect("owner");
        "postgres.public.t".clone_into(&mut owner.table);
        cassie
            .midge
            .put_sequence(&sequence)
            .expect("store the earlier sequence");
        run(
            &cassie,
            &source,
            "INSERT INTO t (v) VALUES ('c'), ('d'), ('e')",
        );
    }

    // Act
    let cassie = crate::support_sql::new_local_cassie(&directory).expect("reopen");
    cassie.startup().expect("restart");
    let source = cassie.create_session("root", None);
    let copy = cassie.create_session("root", Some("copy".to_owned()));
    let in_copy = [draw(&cassie, &copy, "t"), draw(&cassie, &copy, "t")];
    let in_source = draw(&cassie, &source, "t");
    run(&cassie, &source, "DROP TABLE t");
    let after_drop = draw(&cassie, &copy, "t");

    // Assert
    assert_eq!(in_copy, [6, 7], "rows of the copy may hold 1 to 5");
    assert_eq!(in_source, 6);
    assert_eq!(after_drop, 8);
    let _ = std::fs::remove_dir_all(directory);
}
