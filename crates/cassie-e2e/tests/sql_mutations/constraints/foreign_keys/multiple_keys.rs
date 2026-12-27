//! A column keeps every foreign key that is declared on it. Row 1 and 2 are in
//! both parents, 3 only in `p` and 4 only in `q`.

use cassie::app::Cassie;
use cassie::types::Value;
use cassie_storage::adapter::set_field_add_failure_point;

use super::support_sql::{data_dir, use_local_storage};
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const BOTH: &str = "CREATE TABLE c (pid INT REFERENCES p(id), \
                    FOREIGN KEY (pid) REFERENCES q(id))";
const FIRST: &str = "c_pid_fkey";
const SECOND: &str = "c_pid_fkey1";
/// The same key two times, once with a name.
const EQUAL: &str = "CREATE TABLE c (pid INT CONSTRAINT k1 REFERENCES p(id) REFERENCES p(id))";

fn parents(label: &str, child: &[&str]) -> SqlFixture {
    let mut setup = vec![
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1), (2), (3)",
        "INSERT INTO q VALUES (1), (2), (4)",
    ];
    setup.extend_from_slice(child);
    sql_fixture(label, &setup)
}

fn names(values: &[&str]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::String((*value).to_owned())])
        .collect()
}

fn ints(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

/// The names of the foreign keys that `pg_constraint` lists.
fn keys(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT conname FROM pg_constraint WHERE contype = 'f' ORDER BY conname")
}

/// Whether `sql` fails and names the foreign key `key`.
fn refused_by(fixture: &SqlFixture, sql: &str, key: &str) -> bool {
    fixture.error(sql).to_string().contains(&format!("'{key}'"))
}

#[test]
fn should_list_both_keys_of_a_column() {
    // Arrange
    let fixture = parents("keys-list", &[]);

    // Act
    fixture.execute(BOTH).expect("create");

    // Assert
    assert_eq!(keys(&fixture), names(&[FIRST, SECOND]));
    assert_eq!(
        fixture.rows(
            "SELECT constraint_name FROM information_schema.table_constraints \
             WHERE constraint_type = 'FOREIGN KEY' ORDER BY constraint_name"
        ),
        names(&[FIRST, SECOND])
    );
}

#[test]
fn should_check_a_new_row_against_every_key_of_its_column() {
    // Arrange
    let fixture = parents("keys-insert", &[BOTH]);

    // Act
    let only_in_p = refused_by(&fixture, "INSERT INTO c VALUES (3)", SECOND);
    let only_in_q = refused_by(&fixture, "INSERT INTO c VALUES (4)", FIRST);
    let in_both = fixture.execute("INSERT INTO c VALUES (1)");

    // Assert
    assert!(only_in_p);
    assert!(only_in_q);
    assert!(in_both.is_ok());
}

#[test]
fn should_keep_both_keys_of_two_inline_references() {
    // Arrange
    let fixture = parents("keys-inline", &[]);

    // Act
    fixture
        .execute("CREATE TABLE c (pid INT REFERENCES p(id) REFERENCES q(id))")
        .expect("create");

    // Assert
    assert_eq!(keys(&fixture), names(&[FIRST, SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (4)", FIRST));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (3)", SECOND));
}

#[test]
fn should_add_a_second_key_to_a_column() {
    // Arrange
    let fixture = parents("keys-alter", &["CREATE TABLE c (pid INT REFERENCES p(id))"]);

    // Act
    fixture
        .execute("ALTER TABLE c ADD CONSTRAINT c_q FOREIGN KEY (pid) REFERENCES q(id)")
        .expect("add");

    // Assert
    assert_eq!(keys(&fixture), names(&[FIRST, "c_q"]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (4)", FIRST));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (3)", "c_q"));
}

#[test]
fn should_add_a_column_with_two_keys() {
    // Arrange
    let fixture = parents("keys-add-column", &["CREATE TABLE c (n INT)"]);

    // Act
    fixture
        .execute("ALTER TABLE c ADD COLUMN pid INT REFERENCES p(id) REFERENCES q(id)")
        .expect("add column");

    // Assert
    assert_eq!(keys(&fixture), names(&[FIRST, SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (1, 4)", FIRST));
}

#[test]
fn should_refuse_a_parent_delete_that_either_key_restricts() {
    // Arrange
    let fixture = parents("keys-restrict", &[BOTH, "INSERT INTO c VALUES (1)"]);

    // Act
    let from_p = refused_by(&fixture, "DELETE FROM p WHERE id = 1", FIRST);
    let from_q = refused_by(&fixture, "DELETE FROM q WHERE id = 1", SECOND);

    // Assert
    assert!(from_p);
    assert!(from_q);
}

#[test]
fn should_run_the_delete_action_of_each_key() {
    // Arrange
    let fixture = parents(
        "keys-actions",
        &[
            "CREATE TABLE c (n INT, pid INT REFERENCES p(id) ON DELETE CASCADE, \
             FOREIGN KEY (pid) REFERENCES q(id) ON DELETE SET NULL)",
            "INSERT INTO c VALUES (1, 1), (2, 2)",
        ],
    );

    // Act
    fixture.execute("DELETE FROM p WHERE id = 1").expect("p");
    fixture.execute("DELETE FROM q WHERE id = 2").expect("q");

    // Assert
    assert_eq!(
        fixture.rows("SELECT n, pid FROM c ORDER BY n"),
        vec![vec![Value::Int64(2), Value::Null]]
    );
}

// Control: passes without the fix as well.
#[test]
fn should_set_the_column_default_for_a_further_key() {
    // Arrange
    let fixture = parents(
        "keys-default",
        &[
            "CREATE TABLE c (pid INT DEFAULT 1 REFERENCES p(id), \
             FOREIGN KEY (pid) REFERENCES q(id) ON DELETE SET DEFAULT)",
            "INSERT INTO c VALUES (2)",
        ],
    );

    // Act
    fixture.execute("DELETE FROM q WHERE id = 2").expect("q");

    // Assert
    assert_eq!(fixture.rows("SELECT pid FROM c"), ints(&[1]));
}

#[test]
fn should_check_a_cascaded_value_against_the_other_key() {
    // Arrange
    let fixture = parents(
        "keys-cascade-update",
        &[
            "CREATE TABLE c (pid INT REFERENCES p(id) ON UPDATE CASCADE, \
             FOREIGN KEY (pid) REFERENCES q(id))",
            "INSERT INTO c VALUES (1)",
            "BEGIN",
        ],
    );

    // Act
    let refused = refused_by(&fixture, "UPDATE p SET id = 5 WHERE id = 1", SECOND);

    // Assert
    assert!(refused);
}

#[test]
fn should_drop_only_the_named_key() {
    // Arrange
    let fixture = parents("keys-drop-first", &[BOTH]);

    // Act
    fixture
        .execute("ALTER TABLE c DROP CONSTRAINT c_pid_fkey")
        .expect("drop");

    // Assert
    assert_eq!(keys(&fixture), names(&[SECOND]));
    assert!(fixture.execute("INSERT INTO c VALUES (4)").is_ok());
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (3)", SECOND));
}

#[test]
fn should_drop_a_numbered_key_by_its_name() {
    // Arrange
    let fixture = parents("keys-drop-second", &[BOTH]);

    // Act
    fixture
        .execute("ALTER TABLE c DROP CONSTRAINT c_pid_fkey1")
        .expect("drop");

    // Assert
    assert_eq!(keys(&fixture), names(&[FIRST]));
    assert!(fixture.execute("INSERT INTO c VALUES (3)").is_ok());
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (4)", FIRST));
}

#[test]
fn should_refuse_a_name_that_another_key_of_the_column_has() {
    // Arrange
    let fixture = parents("keys-same-name", &[]);
    let create_both = "CREATE TABLE c (pid INT, \
                       CONSTRAINT k FOREIGN KEY (pid) REFERENCES p(id), \
                       CONSTRAINT k FOREIGN KEY (pid) REFERENCES q(id))";

    // Act
    let created = fixture.error(create_both).sql_state().to_string();
    fixture
        .execute("CREATE TABLE c (pid INT, CONSTRAINT k FOREIGN KEY (pid) REFERENCES p(id))")
        .expect("create");
    let added = fixture
        .error("ALTER TABLE c ADD CONSTRAINT k FOREIGN KEY (pid) REFERENCES q(id)")
        .sql_state()
        .to_string();

    // Assert
    assert_eq!(created, "42710");
    assert_eq!(added, "42710");
    assert_eq!(keys(&fixture), names(&["k"]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (4)", "k"));
}

#[test]
fn should_keep_the_other_key_when_a_parent_is_dropped() {
    // Arrange
    let fixture = parents("keys-drop-parent", &[BOTH]);

    // Act
    fixture.execute("DROP TABLE p CASCADE").expect("drop");

    // Assert
    assert_eq!(keys(&fixture), names(&[SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (3)", SECOND));
    assert!(fixture.execute("INSERT INTO c VALUES (4)").is_ok());
}

#[test]
fn should_keep_both_keys_through_renames() {
    // Arrange
    let fixture = parents("keys-rename", &[BOTH]);

    // Act
    fixture
        .execute("ALTER TABLE c RENAME COLUMN pid TO parent")
        .expect("rename column");
    fixture
        .execute("ALTER TABLE q RENAME TO r")
        .expect("rename parent");

    // Assert
    assert_eq!(keys(&fixture).len(), 2);
    assert!(fixture.execute("INSERT INTO c VALUES (3)").is_err());
    assert!(fixture.execute("INSERT INTO c VALUES (4)").is_err());
    assert!(fixture.execute("INSERT INTO c VALUES (1)").is_ok());
}

// Control: passes without the fix as well.
#[test]
fn should_drop_every_key_of_a_dropped_column() {
    // Arrange
    let fixture = parents(
        "keys-drop-column",
        &["CREATE TABLE c (n INT, pid INT REFERENCES p(id), \
             FOREIGN KEY (pid) REFERENCES q(id))"],
    );

    // Act
    fixture
        .execute("ALTER TABLE c DROP COLUMN pid")
        .expect("drop column");

    // Assert
    assert_eq!(keys(&fixture), names(&[]));
    assert!(fixture.execute("DELETE FROM p WHERE id = 3").is_ok());
    assert!(fixture.execute("DELETE FROM q WHERE id = 4").is_ok());
}

// Control: passes without the fix as well.
#[test]
fn should_check_stored_rows_against_a_further_key() {
    // Arrange
    let fixture = parents(
        "keys-existing",
        &[
            "CREATE TABLE c (pid INT REFERENCES p(id))",
            "INSERT INTO c VALUES (3)",
        ],
    );

    // Act
    let added = fixture
        .error("ALTER TABLE c ADD CONSTRAINT c_q FOREIGN KEY (pid) REFERENCES q(id)")
        .sql_state()
        .to_string();

    // Assert
    assert_eq!(added, "23503");
    assert_eq!(keys(&fixture), names(&[FIRST]));
    assert!(fixture.execute("INSERT INTO c VALUES (3)").is_ok());
}

/// Two keys of one column that reference two columns of one table. The value 1
/// is the `id` of one parent row and the `alt` of the other.
fn two_referenced_columns(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE p (id INT PRIMARY KEY, alt INT UNIQUE)",
            "INSERT INTO p VALUES (1, 2), (2, 1)",
            "CREATE TABLE c (v INT REFERENCES p(id), FOREIGN KEY (v) REFERENCES p(alt))",
        ],
    )
}

/// Runs `delete` in a transaction, adds a child of the value 1 beside it, and
/// returns the SQLSTATE that refuses the commit.
fn commit_beside_a_child(fixture: &SqlFixture, delete: &str) -> Option<String> {
    let parent = fixture.cassie.create_session("tester", None);
    for sql in ["BEGIN", delete] {
        fixture.cassie.execute_sql(&parent, sql, vec![]).expect(sql);
    }
    fixture.execute("INSERT INTO c VALUES (1)").expect("child");
    fixture
        .cassie
        .execute_sql(&parent, "COMMIT", vec![])
        .err()
        .map(|error| error.sql_state().to_string())
}

#[test]
fn should_refuse_a_commit_that_removes_the_key_of_the_first_column() {
    // Arrange
    let fixture = two_referenced_columns("keys-first-column");

    // Act
    let refused = commit_beside_a_child(&fixture, "DELETE FROM p WHERE id = 1");

    // Assert
    assert_eq!(refused.as_deref(), Some("23503"));
}

// Control: passes without the fix as well. It holds the two keys apart at
// COMMIT, where the removed parent values are grouped.
#[test]
fn should_refuse_a_commit_that_removes_the_key_of_the_second_column() {
    // Arrange
    let fixture = two_referenced_columns("keys-second-column");

    // Act
    let refused = commit_beside_a_child(&fixture, "DELETE FROM p WHERE id = 2");

    // Assert
    assert_eq!(refused.as_deref(), Some("23503"));
}

#[test]
fn should_keep_both_keys_after_a_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("keys-restart");
    let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (3)",
        "INSERT INTO q VALUES (4)",
        BOTH,
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let reopened = Cassie::new_with_data_dir(&path).expect("reopen");
    reopened.startup().expect("restart");
    let session = reopened.create_session("tester", None);
    let only_in_p = reopened.execute_sql(&session, "INSERT INTO c VALUES (3)", vec![]);
    let only_in_q = reopened.execute_sql(&session, "INSERT INTO c VALUES (4)", vec![]);

    // Assert
    assert!(only_in_p.is_err());
    assert!(only_in_q.is_err());
    drop(session);
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_keep_an_equal_key_that_has_no_name() {
    // Arrange
    let declarations: [&[&str]; 4] = [
        &[EQUAL],
        &["CREATE TABLE c (pid INT CONSTRAINT k1 REFERENCES p(id), \
           FOREIGN KEY (pid) REFERENCES p(id))"],
        &[
            "CREATE TABLE c (pid INT, CONSTRAINT k1 FOREIGN KEY (pid) REFERENCES p(id), \
           FOREIGN KEY (pid) REFERENCES p(id))",
        ],
        &[
            "CREATE TABLE c (n INT)",
            "ALTER TABLE c ADD COLUMN pid INT CONSTRAINT k1 REFERENCES p(id) REFERENCES p(id)",
        ],
    ];

    for (index, declared) in declarations.iter().enumerate() {
        let fixture = parents(&format!("keys-equal-{index}"), declared);

        // Act
        let listed = keys(&fixture);
        fixture
            .execute("ALTER TABLE c DROP CONSTRAINT k1")
            .expect("drop");
        let forbidden = fixture.execute("INSERT INTO c (pid) VALUES (4)");

        // Assert
        assert_eq!(listed, names(&[FIRST, "k1"]), "{declared:?}");
        assert_eq!(keys(&fixture), names(&[FIRST]), "{declared:?}");
        assert_eq!(
            forbidden.expect_err("no row 4 in p").sql_state(),
            "23503",
            "{declared:?}"
        );
    }
}

#[test]
fn should_number_an_equal_key_when_neither_has_a_name() {
    // Arrange
    let fixture = parents("keys-equal-unnamed", &[]);

    // Act
    fixture
        .execute("CREATE TABLE c (pid INT REFERENCES p(id) REFERENCES p(id))")
        .expect("create");

    // Assert
    assert_eq!(keys(&fixture), names(&[FIRST, SECOND]));
}

// Control: passes without the fix as well.
#[test]
fn should_keep_the_equal_key_that_is_declared_after_one_without_a_name() {
    // Arrange
    let fixture = parents(
        "keys-equal-reverse",
        &["CREATE TABLE c (pid INT REFERENCES p(id) CONSTRAINT k1 REFERENCES p(id))"],
    );

    // Act
    let listed = keys(&fixture);
    fixture
        .execute("ALTER TABLE c DROP CONSTRAINT k1")
        .expect("drop");

    // Assert
    assert_eq!(listed, names(&[FIRST, "k1"]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (4)", FIRST));
}

#[test]
fn should_run_the_action_of_two_equal_keys_once_for_each_row() {
    // Arrange
    let equal = |actions: &str| {
        format!(
            "CREATE TABLE c (n INT, pid INT DEFAULT 2 \
             CONSTRAINT k1 REFERENCES p(id) {actions} REFERENCES p(id) {actions})"
        )
    };
    let row =
        |n: i64, pid: Option<i64>| vec![Value::Int64(n), pid.map_or(Value::Null, Value::Int64)];
    let delete = "DELETE FROM p WHERE id = 1";
    let update = "UPDATE p SET id = 9 WHERE id = 1";
    let cases = [
        ("ON DELETE CASCADE", delete, vec![row(8, Some(3))]),
        (
            "ON DELETE SET NULL",
            delete,
            vec![row(7, None), row(8, Some(3))],
        ),
        (
            "ON DELETE SET DEFAULT",
            delete,
            vec![row(7, Some(2)), row(8, Some(3))],
        ),
        (
            "ON UPDATE CASCADE",
            update,
            vec![row(7, Some(9)), row(8, Some(3))],
        ),
    ];

    for (index, (actions, statement, left)) in cases.into_iter().enumerate() {
        let table = equal(actions);
        let fixture = parents(
            &format!("keys-equal-action-{index}"),
            &[&table, "INSERT INTO c VALUES (7, 1), (8, 3)"],
        );

        // Act
        let changed = fixture.execute(statement).expect(statement);

        // Assert
        assert_eq!(keys(&fixture), names(&[FIRST, "k1"]), "{actions}");
        assert!(changed.command().ends_with(" 1"), "{actions}");
        assert_eq!(
            fixture.rows("SELECT n, pid FROM c ORDER BY n"),
            left,
            "{actions}"
        );
    }
}

#[test]
fn should_list_the_equal_keys_of_a_resumed_column_once() {
    // Arrange
    let fixture = parents("keys-equal-resumed", &["CREATE TABLE c (n INT)"]);
    let add = "ALTER TABLE c ADD COLUMN IF NOT EXISTS pid INT \
               CONSTRAINT k1 REFERENCES p(id) REFERENCES p(id)";

    // Act
    set_field_add_failure_point(true);
    let interrupted = fixture.execute(add);
    set_field_add_failure_point(false);
    fixture.execute(add).expect("resume");

    // Assert
    assert!(interrupted.is_err());
    assert_eq!(keys(&fixture), names(&[FIRST, "k1"]));
}

#[test]
fn should_keep_an_equal_key_after_a_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("keys-equal-restart");
    let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in ["CREATE TABLE p (id INT PRIMARY KEY)", EQUAL] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let reopened = Cassie::new_with_data_dir(&path).expect("reopen");
    reopened.startup().expect("restart");
    let session = reopened.create_session("tester", None);
    let dropped = reopened.execute_sql(&session, "ALTER TABLE c DROP CONSTRAINT k1", vec![]);
    let forbidden = reopened.execute_sql(&session, "INSERT INTO c VALUES (4)", vec![]);

    // Assert
    assert!(dropped.is_ok());
    assert_eq!(forbidden.expect_err("empty parent").sql_state(), "23503");
    drop(session);
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2519, #2595 and #2603.
#[test]
fn should_keep_the_terms_of_a_key_after_a_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("keys-terms-restart");
    let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE p (a INT, b INT, PRIMARY KEY (a, b))",
        "CREATE TABLE c (a INT, b INT)",
        "INSERT INTO c VALUES (9, 9)",
        "ALTER TABLE c ADD CONSTRAINT k FOREIGN KEY (a, b) REFERENCES p \
         DEFERRABLE INITIALLY DEFERRED NOT VALID",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let reopened = Cassie::new_with_data_dir(&path).expect("reopen");
    reopened.startup().expect("restart");
    let session = reopened.create_session("tester", None);
    let definition = reopened
        .execute_sql(
            &session,
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'k'",
            vec![],
        )
        .expect("definition");
    let orphan = reopened.execute_sql(&session, "INSERT INTO c VALUES (1, 2)", vec![]);

    // Assert
    assert_eq!(
        definition.rows(),
        vec![vec![Value::String(
            "FOREIGN KEY (a, b) REFERENCES p(a, b) DEFERRABLE INITIALLY DEFERRED NOT VALID"
                .to_string()
        )]]
    );
    assert!(orphan.is_err());
    drop(session);
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2603.
#[test]
fn should_check_a_key_over_two_columns_of_an_ingested_document() {
    // Arrange
    let fixture = sql_fixture(
        "keys-ingested",
        &[
            "CREATE TABLE p (a INT, b INT, PRIMARY KEY (a, b))",
            "INSERT INTO p VALUES (1, 1), (2, 2)",
            "CREATE TABLE c (a INT, b INT, FOREIGN KEY (a, b) REFERENCES p)",
        ],
    );
    let collection = super::support_sql::canonical_test_collection(&fixture.cassie, "c");
    let document = |a: i64, b: i64| serde_json::json!({"a": a, "b": b});

    // Act
    let orphan = fixture.cassie.ingest_document(&collection, document(1, 2));
    let child = fixture.cassie.ingest_document(&collection, document(2, 2));

    // Assert
    assert!(orphan.is_err());
    assert!(child.is_ok(), "{child:?}");
}
