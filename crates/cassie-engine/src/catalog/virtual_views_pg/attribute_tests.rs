use super::*;
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;

/// Refs #2064.
#[test]
fn should_read_only_the_requested_attribute_schema_among_one_hundred_tables() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    for id in 0..99 {
        run(&format!("CREATE TABLE other_{id} (id INT)"));
    }
    run("CREATE TABLE t (id INT, label TEXT)");
    run("CREATE INDEX other_label ON other_0 (id)");
    ATTRIBUTE_SCHEMA_READS.set(0);

    // Act
    let direct = run(
        "SELECT attname FROM pg_attribute WHERE attrelid = 'public.t'::regclass ORDER BY attnum",
    );
    let reads = ATTRIBUTE_SCHEMA_READS.get();
    let join = run("SELECT a.attname FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relname = 't' ORDER BY a.attnum");

    // Assert
    assert_eq!(
        direct.rows(),
        &[vec![Value::from("id")], vec![Value::from("label")]]
    );
    assert_eq!(join.rows(), direct.rows());
    assert_eq!(reads, 1);
}

/// Refs #2064.
#[test]
fn should_preserve_catalog_predicate_semantics_given_index_or_disjunctive_reads() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    run("CREATE TABLE t (id INT, label TEXT)");
    run("CREATE INDEX by_label ON t (label)");
    run("CREATE TABLE u (other INT)");

    // Act
    let index =
        run("SELECT a.attname FROM pg_attribute AS a WHERE 'by_label'::regclass = a.attrelid");
    let both = run("SELECT attname FROM pg_attribute WHERE attrelid = 't'::regclass OR attrelid = 'u'::regclass ORDER BY attname");
    let error = cassie.execute_sql(
        &session,
        "SELECT attname FROM pg_attribute WHERE 1 / 0 = 1 AND attrelid = 't'::regclass",
        vec![],
    );

    // Assert
    assert_eq!(index.rows(), &[vec![Value::from("label")]]);
    assert_eq!(
        both.rows(),
        &[
            vec![Value::from("id")],
            vec![Value::from("label")],
            vec![Value::from("other")]
        ]
    );
    assert!(error.is_err());
}

/// Refs #2064.
#[test]
fn should_resolve_the_attribute_target_within_the_session_scope() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    run("CREATE TABLE t (public_field INT)");
    run("CREATE SCHEMA other");
    run("CREATE TABLE other.t (old_field INT, live_field TEXT)");
    run("ALTER TABLE other.t DROP COLUMN old_field");
    run("CREATE DATABASE db2");
    let other = cassie.create_session("root", Some("db2".to_owned()));
    cassie
        .execute_sql(&other, "CREATE TABLE t (private_field INT)", vec![])
        .unwrap();
    let read =
        "SELECT a.attname, a.attnum FROM pg_attribute a WHERE a.attrelid = 'public.t'::regclass";

    // Act
    let first = run(read);
    let second = cassie.execute_sql(&other, read, vec![]).unwrap();
    let scoped = run("SELECT a.attname, a.attnum FROM pg_attribute AS a WHERE a.attrelid = 'other.t'::regclass AND NOT a.attisdropped");

    // Assert
    assert_eq!(
        first.rows(),
        &[vec![Value::from("public_field"), Value::Int64(1)]]
    );
    assert_eq!(
        second.rows(),
        &[vec![Value::from("private_field"), Value::Int64(1)]]
    );
    assert_eq!(
        scoped.rows(),
        &[vec![Value::from("live_field"), Value::Int64(2)]]
    );
}
