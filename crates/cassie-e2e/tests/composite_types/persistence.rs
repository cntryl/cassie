//! Composite types and their values survive restart on local storage.

use crate::support_composite_types::{first_column_text, only_text, LocalStore};
use cassie::app::Cassie;

fn run(cassie: &Cassie, sql: &str) -> Vec<Vec<cassie::types::Value>> {
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|_| panic!("statement failed: {sql}"))
        .rows()
        .to_vec()
}

#[test]
fn should_keep_composite_rows_across_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_rows");
    seed(&store);

    // Act
    let cassie = store.open();
    let rows = first_column_text(&run(&cassie, "SELECT a::text FROM homes ORDER BY id"));

    // Assert
    assert_eq!(
        rows,
        vec![Some("(\"x y\",1)".to_owned()), None, Some("(,)".to_owned())]
    );
}

#[test]
fn should_keep_the_type_oid_across_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_oid");
    let before_oid = seed(&store);

    // Act
    let cassie = store.open();
    let after_oid = only_text(&run(
        &cassie,
        "SELECT oid::text FROM pg_type WHERE typname = 'address'",
    ));

    // Assert
    assert!(before_oid.is_some(), "type OID is allocated");
    assert_eq!(before_oid, after_oid, "type OID is durable");
}

#[test]
fn should_keep_the_type_castable_across_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_cast");
    seed(&store);

    // Act
    let cassie = store.open();
    let still_cast = only_text(&run(&cassie, "SELECT '(z,9)'::address::text"));

    // Assert
    assert_eq!(still_cast, Some("(z,9)".to_owned()));
}

/// Creates the type and table, returning the type OID text.
fn seed(store: &LocalStore) -> Option<String> {
    let cassie = store.open();
    run(&cassie, "CREATE TYPE address AS (street text, zip int)");
    run(&cassie, "CREATE TABLE homes (id int, a address)");
    run(
        &cassie,
        "INSERT INTO homes VALUES (1, ROW('x y', 1)), (2, NULL), (3, ROW(NULL, NULL))",
    );
    only_text(&run(
        &cassie,
        "SELECT oid::text FROM pg_type WHERE typname = 'address'",
    ))
}

#[test]
fn should_not_restore_a_dropped_type_after_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_drop");
    {
        let cassie = store.open();
        run(&cassie, "CREATE TYPE address AS (street text, zip int)");
        run(&cassie, "DROP TYPE address");
    }

    // Act
    let cassie = store.open();
    let session = cassie.create_session("tester", None);
    let resolved = cassie.execute_sql(&session, "SELECT '(a,1)'::address::text", vec![]);

    // Assert
    assert!(resolved.is_err(), "dropped type must stay dropped");
}

#[test]
fn should_not_persist_a_rolled_back_create_type() {
    // Arrange
    let store = LocalStore::new("composite_restart_rollback");
    {
        let cassie = store.open();
        let session = cassie.create_session("tester", None);
        for sql in [
            "BEGIN",
            "CREATE TYPE address AS (street text, zip int)",
            "ROLLBACK",
        ] {
            cassie.execute_sql(&session, sql, vec![]).unwrap();
        }
    }

    // Act
    let cassie = store.open();
    let session = cassie.create_session("tester", None);
    let recreated = cassie.execute_sql(
        &session,
        "CREATE TYPE address AS (street text, zip int)",
        vec![],
    );

    // Assert
    assert!(recreated.is_ok(), "rolled-back type left no durable trace");
}

#[test]
fn should_read_rows_written_under_older_revisions_after_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_alter");
    seed(&store);
    {
        let cassie = store.open();
        run(&cassie, "ALTER TYPE address ADD ATTRIBUTE city text");
        run(&cassie, "ALTER TYPE address DROP ATTRIBUTE street");
        run(&cassie, "INSERT INTO homes VALUES (4, ROW(44, 'Oslo'))");
    }

    // Act
    let cassie = store.open();
    let rows = first_column_text(&run(&cassie, "SELECT a::text FROM homes ORDER BY id"));

    // Assert
    assert_eq!(
        rows,
        vec![
            Some("(1,)".to_owned()),
            None,
            Some("(,)".to_owned()),
            Some("(44,Oslo)".to_owned()),
        ]
    );
}

#[test]
fn should_keep_a_renamed_type_across_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_rename");
    seed(&store);
    {
        let cassie = store.open();
        run(&cassie, "ALTER TYPE address RENAME TO place");
    }

    // Act
    let cassie = store.open();
    let cast = only_text(&run(&cassie, "SELECT '(z,9)'::place::text"));

    // Assert
    assert_eq!(cast, Some("(z,9)".to_owned()));
}

#[test]
fn should_keep_the_table_row_type_revision_across_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_row_revision");
    let revision = |cassie: &Cassie| {
        let name = cassie
            .catalog
            .list_collections_canonical()
            .into_iter()
            .map(|collection| collection.name)
            .find(|name| name.rsplit('.').next() == Some("homes"))
            .expect("homes is registered");
        cassie_catalog::user_types::relation_row_type(&cassie.catalog, &name, true)
            .expect("row type")
            .revision
    };
    seed(&store);
    let before = {
        let cassie = store.open();
        run(&cassie, "ALTER TABLE homes ADD COLUMN note text");
        run(&cassie, "ALTER TABLE homes RENAME COLUMN note TO memo");
        revision(&cassie)
    };

    // Act
    let after = revision(&store.open());

    // Assert
    assert_eq!(before, after);
}

#[test]
fn should_keep_the_table_row_type_oid_across_restart() {
    // Arrange
    let store = LocalStore::new("composite_restart_row_oid");
    seed(&store);
    let oid_sql = "SELECT reltype::text FROM pg_class WHERE relname = 'homes'";
    let before = only_text(&run(&store.open(), oid_sql));

    // Act
    let after = only_text(&run(&store.open(), oid_sql));

    // Assert
    assert!(before.is_some());
    assert_eq!(before, after);
}

#[test]
fn should_preserve_jsonb_document_null_in_composite_fields_after_restart() {
    // Arrange
    use cassie::types::Value;

    let store = LocalStore::new("composite_restart_jsonb_null");
    let sql = "SELECT (r).j IS NULL, jsonb_typeof((r).j), r::text FROM docs ORDER BY id";
    let live = {
        let cassie = store.open();
        run(&cassie, "CREATE TYPE doc_record AS (j JSONB)");
        run(
            &cassie,
            "CREATE TABLE docs (id INT PRIMARY KEY, r doc_record)",
        );
        run(
            &cassie,
            "INSERT INTO docs VALUES (1, ROW('null'::jsonb)::doc_record), \
                                     (2, ROW(NULL)::doc_record)",
        );
        run(&cassie, sql)
    };

    // Act
    let reopened = run(&store.open(), sql);

    // Assert
    let expected = vec![
        vec![
            Value::Bool(false),
            Value::from("null"),
            Value::from("(null)"),
        ],
        vec![Value::Bool(true), Value::Null, Value::from("()")],
    ];
    assert_eq!(live, expected);
    assert_eq!(reopened, expected);
}
