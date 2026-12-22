//! A unique column that is added to a table later is like one that the table
//! was created with.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::app::Cassie;
use cassie::types::Value;
use cassie_runtime::CassieError;

use super::support_sql as support;

const ROWS: i64 = 400;

fn is_duplicate<T>(result: &Result<T, CassieError>) -> bool {
    result
        .as_ref()
        .is_err_and(|error| error.to_string().contains("unique"))
}

fn indexes(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT indexname FROM pg_indexes WHERE tablename = 'people' ORDER BY indexname")
}

fn names(names: &[&str]) -> Vec<Vec<Value>> {
    names
        .iter()
        .map(|name| vec![Value::String((*name).to_owned())])
        .collect()
}

#[test]
fn should_find_rows_by_an_added_unique_column_without_a_scan() {
    for around in [["", ""], ["BEGIN", "COMMIT"]] {
        // Arrange
        let fixture = sql_fixture("added_unique_lookup", &["CREATE TABLE people (n INT)"]);
        let steps = [
            around[0],
            "ALTER TABLE people ADD COLUMN email TEXT UNIQUE",
            around[1],
        ];
        for sql in steps.into_iter().filter(|sql| !sql.is_empty()) {
            fixture.execute(sql).unwrap();
        }
        let people = (0..ROWS)
            .map(|n| format!("({n}, 'p{n}')"))
            .collect::<Vec<_>>();
        fixture
            .execute(&format!("INSERT INTO people VALUES {}", people.join(", ")))
            .unwrap();
        let entries = || fixture.cassie.midge.query_scan_entries_for_diagnostics();
        let before = entries();

        // Act
        let found = fixture.rows("SELECT n FROM people WHERE email = 'p77'");
        let read = entries() - before;

        // Assert
        assert_eq!(found, vec![vec![Value::Int64(77)]]);
        assert!(read <= 10, "read {read} entries");
        assert_eq!(indexes(&fixture), names(&["people_email_unique"]));
    }
}

#[test]
fn should_reject_equal_spellings_in_an_added_unique_jsonb_column() {
    // Arrange
    let fixture = sql_fixture(
        "added_unique_jsonb",
        &[
            "CREATE TABLE people (n INT)",
            "ALTER TABLE people ADD COLUMN tag JSONB UNIQUE",
            "INSERT INTO people VALUES (1, '1'), (2, '{\"a\": 1, \"b\": [2]}')",
        ],
    );

    // Act
    let number = fixture.execute("INSERT INTO people VALUES (3, '1.0')");
    let object = fixture.execute("INSERT INTO people VALUES (4, '{\"b\": [2.0], \"a\": 1.0}')");
    let both = fixture.execute("INSERT INTO people VALUES (5, '7'), (6, '7.00')");
    let other = fixture.execute("INSERT INTO people VALUES (7, '1.5')");

    // Assert
    assert!(is_duplicate(&number), "{number:?}");
    assert!(is_duplicate(&object), "{object:?}");
    assert!(is_duplicate(&both), "{both:?}");
    assert!(other.is_ok(), "{other:?}");
}

#[test]
fn should_index_the_default_that_an_added_unique_column_gives_the_only_row() {
    // Arrange
    let fixture = sql_fixture(
        "added_unique_default",
        &[
            "CREATE TABLE people (n INT)",
            "INSERT INTO people VALUES (1)",
            "ALTER TABLE people ADD COLUMN email TEXT DEFAULT 'none' UNIQUE",
        ],
    );

    // Act
    let found = fixture.rows("SELECT n FROM people WHERE email = 'none'");
    let duplicate = fixture.execute("INSERT INTO people (n) VALUES (2)");
    fixture
        .execute("DELETE FROM people WHERE email = 'none'")
        .unwrap();
    let again = fixture.execute("INSERT INTO people (n) VALUES (3)");

    // Assert
    assert_eq!(found, vec![vec![Value::Int64(1)]]);
    assert!(is_duplicate(&duplicate), "{duplicate:?}");
    assert!(again.is_ok(), "{again:?}");
}

#[test]
fn should_drop_the_index_with_an_added_unique_column() {
    // Arrange
    let fixture = sql_fixture(
        "added_unique_dropped",
        &[
            "CREATE TABLE people (n INT PRIMARY KEY)",
            "ALTER TABLE people ADD COLUMN email TEXT UNIQUE",
            "INSERT INTO people VALUES (1, 'a')",
        ],
    );

    // Act
    let with_column = indexes(&fixture);
    fixture
        .execute("ALTER TABLE people DROP COLUMN email")
        .unwrap();
    let without_column = indexes(&fixture);
    fixture
        .execute("ALTER TABLE people ADD COLUMN email TEXT UNIQUE")
        .unwrap();
    let reused = fixture.execute("INSERT INTO people VALUES (2, 'a')");

    // Assert
    assert_eq!(with_column, names(&["people_email_unique", "people_pkey"]));
    assert_eq!(without_column, names(&["people_pkey"]));
    assert!(reused.is_ok(), "{reused:?}");
}

#[test]
fn should_drop_the_index_with_the_constraint_of_an_added_column() {
    // Arrange
    let fixture = sql_fixture(
        "added_unique_constraint_dropped",
        &[
            "CREATE TABLE people (n INT)",
            "ALTER TABLE people ADD COLUMN email TEXT CONSTRAINT one_email UNIQUE",
            "INSERT INTO people VALUES (1, 'a')",
        ],
    );

    // Act
    let with_constraint = indexes(&fixture);
    let refused = fixture.execute("INSERT INTO people VALUES (2, 'a')");
    fixture
        .execute("ALTER TABLE people DROP CONSTRAINT one_email")
        .unwrap();
    let without_constraint = indexes(&fixture);
    let allowed = fixture.execute("INSERT INTO people VALUES (3, 'a')");

    // Assert
    assert_eq!(with_constraint, names(&["one_email"]));
    assert!(is_duplicate(&refused), "{refused:?}");
    assert_eq!(without_constraint, names(&[]));
    assert!(allowed.is_ok(), "{allowed:?}");
}

#[test]
fn should_keep_an_index_of_the_same_name_when_a_unique_column_is_added() {
    for around in [["", ""], ["BEGIN", "COMMIT"]] {
        // Arrange
        let fixture = sql_fixture(
            "added_unique_name_taken",
            &["CREATE TABLE people (n INT, city TEXT)"],
        );
        let steps = [
            around[0],
            "CREATE INDEX people_email_unique ON people (city)",
            "INSERT INTO people VALUES (1, 'Oslo')",
            "ALTER TABLE people ADD COLUMN email TEXT UNIQUE",
            "INSERT INTO people VALUES (2, 'Rome', 'a')",
            around[1],
        ];
        for sql in steps.into_iter().filter(|sql| !sql.is_empty()) {
            fixture.execute(sql).unwrap();
        }

        // Act
        let by_city = fixture.rows("SELECT n FROM people WHERE city = 'Oslo'");
        let duplicate = fixture.execute("INSERT INTO people VALUES (3, 'Rome', 'a')");

        // Assert
        assert_eq!(by_city, vec![vec![Value::Int64(1)]]);
        assert!(is_duplicate(&duplicate), "{duplicate:?}");
    }
}

#[test]
fn should_keep_the_index_of_an_added_unique_column_after_a_restart() {
    // Arrange
    support::use_local_storage();
    let path = support::data_dir("added_unique_restart");
    {
        let cassie = Cassie::new_with_data_dir(&path).expect("create Cassie");
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("tester", None);
        for sql in [
            "CREATE TABLE people (n INT)",
            "ALTER TABLE people ADD COLUMN tag JSONB UNIQUE",
            "INSERT INTO people VALUES (1, '1')",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }
    }
    let cassie = Cassie::new_with_data_dir(&path).expect("reopen Cassie");
    cassie.startup().expect("restart Cassie");
    let session = cassie.create_session("tester", None);

    // Act
    let duplicate = cassie.execute_sql(&session, "INSERT INTO people VALUES (2, '1.0')", vec![]);
    let other = cassie.execute_sql(&session, "INSERT INTO people VALUES (3, '2')", vec![]);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);

    // Assert
    assert!(is_duplicate(&duplicate), "{duplicate:?}");
    assert!(other.is_ok(), "{other:?}");
}
