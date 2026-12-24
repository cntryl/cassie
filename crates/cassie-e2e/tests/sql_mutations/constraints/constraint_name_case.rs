//! Constraint names that differ only in case are different names, as in
//! `PostgreSQL`.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const CHECKS: &str = "CREATE TABLE c (x INT CONSTRAINT \"A\" CHECK (x > 0), \
                      y INT CONSTRAINT \"a\" CHECK (y > 0))";
const KEYS: &str = "CREATE TABLE c (x INT CONSTRAINT \"K\" REFERENCES p(id), \
                    y INT CONSTRAINT \"k\" REFERENCES p(id))";

fn parent(label: &str, child: &[&str]) -> SqlFixture {
    let mut setup = vec![
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1), (2)",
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

/// The names of the CHECKs and foreign keys that `pg_constraint` lists.
fn listed(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT conname FROM pg_constraint WHERE contype IN ('c', 'f') ORDER BY conname")
}

/// Whether `sql` fails and names the constraint `name`.
fn refused_by(fixture: &SqlFixture, sql: &str, name: &str) -> bool {
    fixture
        .error(sql)
        .to_string()
        .contains(&format!("'{name}'"))
}

#[test]
fn should_create_checks_whose_names_differ_in_case() {
    // Arrange
    let fixture = parent("name-case-checks", &[]);

    // Act
    fixture.execute(CHECKS).expect("create");

    // Assert
    assert_eq!(listed(&fixture), names(&["A", "a"]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (-1, 1)", "A"));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (1, -1)", "a"));
}

#[test]
fn should_create_foreign_keys_whose_names_differ_in_case() {
    // Arrange
    let fixture = parent("name-case-keys", &[]);

    // Act
    fixture.execute(KEYS).expect("create");

    // Assert
    assert_eq!(listed(&fixture), names(&["K", "k"]));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (9, 1)", "K"));
    assert!(refused_by(&fixture, "INSERT INTO c VALUES (1, 9)", "k"));
}

#[test]
fn should_add_constraints_whose_names_differ_in_case() {
    // Arrange
    let fixture = parent(
        "name-case-add",
        &["CREATE TABLE c (x INT CONSTRAINT \"A\" CHECK (x > 0) \
           CONSTRAINT \"K\" REFERENCES p(id), y INT)"],
    );

    // Act
    for sql in [
        "ALTER TABLE c ADD CONSTRAINT \"a\" CHECK (y > 0)",
        "ALTER TABLE c ADD CONSTRAINT \"k\" FOREIGN KEY (x) REFERENCES p(id)",
        "ALTER TABLE c ADD COLUMN z INT CONSTRAINT \"KK\" CHECK (z > 0) \
         CONSTRAINT \"kk\" REFERENCES p(id)",
    ] {
        fixture.execute(sql).expect(sql);
    }

    // Assert
    assert_eq!(listed(&fixture), names(&["A", "K", "KK", "a", "k", "kk"]));
}

#[test]
fn should_not_number_the_checks_of_columns_that_differ_in_case() {
    // Arrange
    let fixture = parent("name-case-columns", &[]);

    // Act
    fixture
        .execute("CREATE TABLE c (\"Xx\" INT CHECK (\"Xx\" > 0), xx INT CHECK (xx > 0))")
        .expect("create");

    // Assert
    assert_eq!(listed(&fixture), names(&["c_Xx_check", "c_xx_check"]));
}

#[test]
fn should_drop_only_the_constraint_with_the_same_spelling() {
    // Arrange
    let cases = [
        (
            "a",
            CHECKS,
            "A",
            "INSERT INTO c VALUES (-1, 1)",
            "INSERT INTO c VALUES (1, -1)",
        ),
        (
            "A",
            CHECKS,
            "a",
            "INSERT INTO c VALUES (1, -1)",
            "INSERT INTO c VALUES (-1, 1)",
        ),
        (
            "k",
            KEYS,
            "K",
            "INSERT INTO c VALUES (9, 1)",
            "INSERT INTO c VALUES (1, 9)",
        ),
        (
            "K",
            KEYS,
            "k",
            "INSERT INTO c VALUES (1, 9)",
            "INSERT INTO c VALUES (9, 1)",
        ),
    ];

    for (dropped, table, left, refused, accepted) in cases {
        let fixture = parent(&format!("name-case-drop-{dropped}"), &[table]);

        // Act
        fixture
            .execute(&format!("ALTER TABLE c DROP CONSTRAINT \"{dropped}\""))
            .expect("drop");

        // Assert
        assert_eq!(listed(&fixture), names(&[left]), "{dropped}");
        assert!(refused_by(&fixture, refused, left), "{dropped}");
        fixture.execute(accepted).expect(accepted);
    }
}

#[test]
fn should_check_the_types_of_a_key_that_a_statement_does_not_drop() {
    // Arrange
    let fixture = parent(
        "name-case-type",
        &["CREATE TABLE c (x INT CONSTRAINT \"K\" REFERENCES p(id) \
           CONSTRAINT \"k\" REFERENCES p(id))"],
    );

    // Act
    let refused = fixture
        .error("ALTER TABLE c DROP CONSTRAINT \"K\", ALTER COLUMN x TYPE TEXT")
        .sql_state()
        .to_owned();

    // Assert
    assert_eq!(refused, "42804");
}
