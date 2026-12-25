//! A column keeps every CHECK that is declared on it, and the UNIQUE constraint
//! that it has.

use cassie::app::Cassie;
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

use super::support_sql::{data_dir, use_local_storage};
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const FIRST: &str = "s_v_check";
const SECOND: &str = "s_v_check1";
/// Two checks in one declaration.
const BOTH: &str = "CREATE TABLE s (v INT CHECK (v > 0) CHECK (v < 10))";
/// A check, and a second one that is added under a name.
const FIRST_CHECK: &str = "CREATE TABLE s (v INT CHECK (v > 0))";
const ADD_SMALL: &str = "ALTER TABLE s ADD CONSTRAINT s_small CHECK (v < 10)";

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

/// The names of the constraints of `contype` that `pg_constraint` lists.
fn listed(fixture: &SqlFixture, contype: &str) -> Vec<Vec<Value>> {
    fixture.rows(&format!(
        "SELECT conname FROM pg_constraint WHERE contype = '{contype}' ORDER BY conname"
    ))
}

/// Whether `sql` fails on the CHECK `name`.
fn refused_by(fixture: &SqlFixture, sql: &str, name: &str) -> bool {
    fixture
        .error(sql)
        .to_string()
        .contains(&format!("check constraint '{name}'"))
}

/// The SQLSTATE of each of `statements`, which all must fail.
fn states(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|sql| fixture.error(sql).sql_state().to_owned())
        .collect()
}

#[test]
fn should_keep_the_first_check_when_a_second_is_added() {
    // Arrange
    let fixture = sql_fixture("checks-add-named", &[FIRST_CHECK]);

    // Act
    fixture.execute(ADD_SMALL).expect("add");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&["s_small", FIRST]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (-5)", FIRST));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (50)", "s_small"));
}

#[test]
fn should_add_a_check_without_a_name() {
    // Arrange
    let fixture = sql_fixture("checks-add-unnamed", &[FIRST_CHECK]);

    // Act
    fixture
        .execute("ALTER TABLE s ADD CHECK (v < 10)")
        .expect("add");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&[FIRST, SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (-5)", FIRST));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (50)", SECOND));
}

#[test]
fn should_create_a_column_with_several_checks() {
    // Arrange
    let fixture = sql_fixture("checks-create", &[]);

    // Act
    fixture
        .execute("CREATE TABLE s (v INT CHECK (v > 0) CHECK (v < 10), CHECK (v <> 3))")
        .expect("create");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&[FIRST, SECOND, "s_v_check2"]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (-1)", FIRST));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (20)", SECOND));
    assert!(refused_by(
        &fixture,
        "INSERT INTO s VALUES (3)",
        "s_v_check2"
    ));
    assert!(fixture.execute("INSERT INTO s VALUES (4)").is_ok());
}

#[test]
fn should_keep_two_checks_with_the_same_rule() {
    // Arrange
    let fixture = sql_fixture("checks-same-rule", &[]);

    // Act
    fixture
        .execute("CREATE TABLE s (v INT CHECK (v > 0) CHECK (v > 0))")
        .expect("create");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&[FIRST, SECOND]));
}

#[test]
fn should_list_every_check_of_a_column_in_the_catalogs() {
    // Arrange
    let fixture = sql_fixture("checks-catalogs", &[FIRST_CHECK]);

    // Act
    fixture.execute(ADD_SMALL).expect("add");

    // Assert
    assert_eq!(
        fixture.rows(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE contype = 'c' ORDER BY conname"
        ),
        names(&["CHECK ((v < 10))", "CHECK ((v > 0))"])
    );
    assert_eq!(
        fixture.rows("SELECT relchecks FROM pg_class WHERE relname = 's'"),
        ints(&[2])
    );
    assert_eq!(
        fixture.rows(
            "SELECT constraint_name FROM information_schema.table_constraints \
             WHERE constraint_type = 'CHECK' AND table_name = 's' ORDER BY constraint_name"
        ),
        names(&["s_small", FIRST])
    );
}

#[test]
fn should_refuse_a_repeated_check_name_in_a_new_table() {
    // Arrange
    let fixture = sql_fixture("checks-repeated-create", &[]);

    // Act
    let refused = states(
        &fixture,
        &[
            "CREATE TABLE s (v INT CONSTRAINT a CHECK (v > 0), w INT CONSTRAINT a CHECK (w < 10))",
            "CREATE TABLE s (v INT CHECK (v > 0), CONSTRAINT s_v_check CHECK (v < 10))",
        ],
    );

    // Assert
    assert_eq!(refused, ["42710", "42710"]);
}

#[test]
fn should_refuse_to_add_a_check_under_a_name_the_table_has() {
    // Arrange
    let fixture = sql_fixture(
        "checks-repeated-alter",
        &["CREATE TABLE s (v INT CONSTRAINT a CHECK (v > 0), w INT)"],
    );

    // Act
    let refused = states(
        &fixture,
        &[
            "ALTER TABLE s ADD CONSTRAINT a CHECK (v < 10)",
            "ALTER TABLE s ADD CONSTRAINT A CHECK (w < 10)",
            "ALTER TABLE s ADD COLUMN x INT CONSTRAINT a CHECK (x > 0)",
        ],
    );

    // Assert
    assert_eq!(refused, ["42710", "42710", "42710"]);
    assert_eq!(listed(&fixture, "c"), names(&["a"]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (-1, 50)", "a"));
}

#[test]
fn should_number_past_a_declared_name_of_the_generated_form() {
    // Arrange
    let fixture = sql_fixture("checks-declared-generated", &[]);

    // Act
    fixture
        .execute("CREATE TABLE s (v INT CONSTRAINT s_v_check CHECK (v > 0), CHECK (v < 10))")
        .expect("create");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&[FIRST, SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (20)", SECOND));
}

#[test]
fn should_give_the_checks_of_an_added_column_their_own_names() {
    // Arrange
    let fixture = sql_fixture(
        "checks-add-column",
        &["CREATE TABLE s (k INT)", "INSERT INTO s VALUES (1)"],
    );

    // Act
    fixture
        .execute("ALTER TABLE s ADD COLUMN v INT DEFAULT 5 CHECK (v > 0) CHECK (v < 10)")
        .expect("add column");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&[FIRST, SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (2, 20)", SECOND));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (3, -1)", FIRST));
}

#[test]
fn should_drop_only_the_named_check() {
    // Arrange
    let fixture = sql_fixture("checks-drop-added", &[FIRST_CHECK, ADD_SMALL]);

    // Act
    fixture
        .execute("ALTER TABLE s DROP CONSTRAINT s_small")
        .expect("drop");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&[FIRST]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (-5)", FIRST));
    assert!(fixture.execute("INSERT INTO s VALUES (50)").is_ok());
}

#[test]
fn should_reuse_the_free_name_of_a_dropped_check() {
    // Arrange
    let fixture = sql_fixture("checks-drop-first", &[BOTH]);

    // Act
    fixture
        .execute("ALTER TABLE s DROP CONSTRAINT s_v_check")
        .expect("drop");
    let below = fixture.execute("INSERT INTO s VALUES (-1)");
    let kept = refused_by(&fixture, "INSERT INTO s VALUES (20)", SECOND);
    fixture
        .execute("ALTER TABLE s ADD CHECK (v <> 7)")
        .expect("add");

    // Assert
    assert!(below.is_ok());
    assert!(kept);
    assert_eq!(listed(&fixture, "c"), names(&[FIRST, SECOND]));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (7)", FIRST));
}

#[test]
fn should_drop_every_check_with_its_column() {
    // Arrange
    let fixture = sql_fixture(
        "checks-drop-column",
        &["CREATE TABLE s (k INT, v INT CHECK (v > 0))", ADD_SMALL],
    );

    // Act
    fixture
        .execute("ALTER TABLE s DROP COLUMN v")
        .expect("drop column");
    let remaining = listed(&fixture, "c");
    fixture
        .execute("ALTER TABLE s ADD COLUMN v INT")
        .expect("add column");

    // Assert
    assert_eq!(remaining, Vec::<Vec<Value>>::new());
    assert!(fixture.execute("INSERT INTO s VALUES (1, -100)").is_ok());
}

#[test]
fn should_keep_every_check_through_renames() {
    // Arrange
    let fixture = sql_fixture(
        "checks-rename",
        &[
            "CREATE TABLE s (v INT CONSTRAINT low CHECK (v > 0))",
            "ALTER TABLE s ADD CONSTRAINT high CHECK (v < 10)",
        ],
    );

    // Act
    fixture
        .execute("ALTER TABLE s RENAME COLUMN v TO w")
        .expect("rename column");
    fixture
        .execute("ALTER TABLE s RENAME TO t")
        .expect("rename table");

    // Assert
    assert_eq!(listed(&fixture, "c"), names(&["high", "low"]));
    assert!(refused_by(&fixture, "INSERT INTO t VALUES (-1)", "low"));
    assert!(refused_by(&fixture, "INSERT INTO t VALUES (20)", "high"));
}

#[test]
fn should_keep_every_check_through_a_column_type_change() {
    // Arrange
    let fixture = sql_fixture(
        "checks-column-type",
        &[FIRST_CHECK, ADD_SMALL, "INSERT INTO s VALUES (5)"],
    );

    // Act
    fixture
        .execute("ALTER TABLE s ALTER COLUMN v TYPE BIGINT USING v")
        .expect("change type");

    // Assert
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (-1)", FIRST));
    assert!(refused_by(&fixture, "INSERT INTO s VALUES (20)", "s_small"));
}

#[test]
fn should_name_the_added_check_that_stored_rows_break() {
    // Arrange
    let fixture = sql_fixture(
        "checks-stored-rows",
        &[FIRST_CHECK, "INSERT INTO s VALUES (50)"],
    );

    // Act
    let unnamed = refused_by(&fixture, "ALTER TABLE s ADD CHECK (v < 10)", SECOND);
    let named = refused_by(&fixture, ADD_SMALL, "s_small");

    // Assert
    assert!(unnamed);
    assert!(named);
    assert_eq!(listed(&fixture, "c"), names(&[FIRST]));
}

#[test]
fn should_apply_every_check_to_a_changed_row() {
    // Arrange
    let fixture = sql_fixture(
        "checks-changed-rows",
        &[
            "CREATE TABLE s (id INT PRIMARY KEY, v INT CHECK (v > 0))",
            ADD_SMALL,
            "INSERT INTO s VALUES (1, 5)",
            "CREATE TABLE src (id INT, v INT)",
            "INSERT INTO src VALUES (1, -1)",
        ],
    );
    let below = [
        "UPDATE s SET v = -1",
        "INSERT INTO s VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = -1",
        "MERGE INTO s AS t USING src AS u ON t.id = u.id \
         WHEN MATCHED THEN UPDATE SET v = u.v",
    ];

    // Act
    let refused = below.map(|sql| refused_by(&fixture, sql, FIRST));
    let above = refused_by(&fixture, "UPDATE s SET v = 11", "s_small");

    // Assert
    assert_eq!(refused, [true, true, true]);
    assert!(above);
    assert_eq!(fixture.rows("SELECT v FROM s"), ints(&[5]));
}

#[test]
fn should_apply_every_check_to_a_copied_row() {
    // Arrange
    let fixture = sql_fixture("checks-copy", &[FIRST_CHECK, ADD_SMALL]);
    let copy = CopyStatement {
        table: "s".to_string(),
        columns: vec!["v".to_string()],
        format: CopyFormat::Csv,
        header: false,
    };

    // Act
    let copied = fixture
        .cassie
        .copy_from_csv_stdin(&fixture.session, &copy, b"1\n-1\n");

    // Assert
    assert!(copied.is_err());
    assert_eq!(fixture.rows("SELECT v FROM s"), Vec::<Vec<Value>>::new());
}

#[test]
fn should_refuse_a_commit_after_checks_were_added_beside_its_rows() {
    // Arrange
    let fixture = sql_fixture(
        "checks-commit",
        &[
            "CREATE TABLE s (v INT)",
            "BEGIN",
            "INSERT INTO s VALUES (-5)",
        ],
    );
    let other = fixture.cassie.create_session("tester", None);
    for sql in [
        "ALTER TABLE s ADD CONSTRAINT low CHECK (v > 0)",
        "ALTER TABLE s ADD CONSTRAINT high CHECK (v < 10)",
    ] {
        fixture
            .cassie
            .execute_sql(&other, sql, vec![])
            .expect("add beside the open writer");
    }

    // Act
    let committed = fixture.execute("COMMIT");

    // Assert
    assert!(committed.is_err());
    let stored = fixture
        .cassie
        .execute_sql(&other, "SELECT v FROM s", vec![])
        .expect("read");
    assert_eq!(stored.rows().len(), 0);
}

#[test]
fn should_copy_every_check_to_a_table_made_like_another() {
    // Arrange
    let fixture = sql_fixture("checks-like", &[FIRST_CHECK, ADD_SMALL]);

    // Act
    fixture
        .execute("CREATE TABLE copied (LIKE s INCLUDING CONSTRAINTS)")
        .expect("copy");

    // Assert
    assert_eq!(
        states(
            &fixture,
            &[
                "INSERT INTO copied VALUES (-1)",
                "INSERT INTO copied VALUES (50)",
            ],
        ),
        ["23514", "23514"]
    );
}

#[test]
fn should_keep_every_check_after_a_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("checks-restart");
    let cassie = Cassie::new_with_data_dir(&path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [FIRST_CHECK, ADD_SMALL] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let reopened = Cassie::new_with_data_dir(&path).expect("reopen");
    reopened.startup().expect("restart");
    let session = reopened.create_session("tester", None);
    let below = reopened.execute_sql(&session, "INSERT INTO s VALUES (-5)", vec![]);
    let above = reopened.execute_sql(&session, "INSERT INTO s VALUES (50)", vec![]);

    // Assert
    assert!(below.is_err());
    assert!(above.is_err());
    drop(session);
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_add_a_second_unique_constraint_of_a_column() {
    // Arrange
    let fixture = sql_fixture(
        "unique-second",
        &["CREATE TABLE u (v INT CONSTRAINT u_a UNIQUE)"],
    );

    // Act
    let added = fixture.execute("ALTER TABLE u ADD CONSTRAINT u_b UNIQUE (v)");

    // Assert
    assert!(added.is_ok(), "{added:?}");
    assert_eq!(listed(&fixture, "u"), names(&["u_a", "u_b"]));
}

#[test]
fn should_keep_the_first_name_of_a_repeated_unique() {
    // Arrange
    let statements = [
        "CREATE TABLE a (v INT CONSTRAINT a_first UNIQUE, CONSTRAINT a_later UNIQUE (v))",
        "CREATE TABLE b (v INT CONSTRAINT b_first UNIQUE CONSTRAINT b_later UNIQUE)",
        "CREATE TABLE c (v INT CONSTRAINT c_first UNIQUE UNIQUE)",
    ];

    // Act
    let fixture = sql_fixture("unique-repeated", &statements);

    // Assert
    assert_eq!(
        listed(&fixture, "u"),
        names(&["a_first", "b_first", "c_first"])
    );
}
