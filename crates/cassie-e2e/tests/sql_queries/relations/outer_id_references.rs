//! An unqualified `id` in a subquery is the nearest declared column of that
//! name before it is any table's hidden row identity. Expected rows come from
//! PostgreSQL 18.6 unless a test says otherwise.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const SETUP: [&str; 11] = [
    "CREATE TABLE parent (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE child (parent_id INT, w INT)",
    "CREATE TABLE tag (id INT, parent_id INT)",
    "CREATE TABLE other (id INT, z INT)",
    "INSERT INTO parent VALUES (1, 10), (2, 20), (3, 30)",
    "INSERT INTO child VALUES (1, 100), (2, 200)",
    "INSERT INTO tag VALUES (7, 1)",
    "INSERT INTO other VALUES (1, 1), (2, 2), (4, 4)",
    "CREATE VIEW parents AS SELECT id, v FROM parent",
    "CREATE TABLE upper_child (\"ID\" INT, parent_id INT)",
    "INSERT INTO upper_child VALUES (7, 1), (8, 2)",
];

fn fixture() -> SqlFixture {
    sql_fixture("outer-id-references", &SETUP)
}

/// The rows as text, or the error's state.
pub(super) fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => format!("{other:?}"),
    };
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.descriptor().sql_state.to_string(),
    }
}

#[test]
fn should_read_the_outer_id_from_each_kind_of_subquery() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT (SELECT w FROM child WHERE parent_id = id) AS w FROM parent ORDER BY v", "100 200 -"),
        ("SELECT p.v, c.w FROM parent p CROSS JOIN LATERAL (SELECT w FROM child WHERE parent_id = id) c ORDER BY p.v", "10|100 20|200"),
        ("SELECT v FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "30"),
        ("SELECT v FROM parent WHERE 100 IN (SELECT w FROM child WHERE parent_id = id) ORDER BY v", "10"),
        ("SELECT v FROM parent WHERE 100 NOT IN (SELECT w FROM child WHERE parent_id = id) ORDER BY v", "20 30"),
        ("SELECT array_to_string(ARRAY(SELECT w FROM child WHERE parent_id = id), ',') AS ws FROM parent WHERE v < 30 ORDER BY v", "100 200"),
        ("SELECT v FROM parent WHERE 200 = ANY (SELECT w FROM child WHERE parent_id = id) ORDER BY v", "20"),
        ("SELECT v FROM parent WHERE 150 > ALL (SELECT w FROM child WHERE parent_id = id) ORDER BY v", "10 30"),
        ("SELECT v FROM parent WHERE (SELECT count(*) FROM child WHERE parent_id = id) = 1 ORDER BY v", "10 20"),
        ("SELECT v FROM parent ORDER BY (SELECT w FROM child WHERE parent_id = id) DESC NULLS LAST", "20 10 30"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}

#[test]
fn should_read_the_outer_id_within_the_clauses_of_a_subquery() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("SELECT v FROM parent WHERE EXISTS (SELECT count(*) FROM child WHERE parent_id = id HAVING count(*) > 0) ORDER BY v", "10 20"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT max(w) FROM child GROUP BY parent_id HAVING parent_id = id) ORDER BY v", "10 20"),
        ("SELECT (SELECT w FROM child WHERE parent_id <= id ORDER BY abs(parent_id - id), w LIMIT 1) AS w FROM parent ORDER BY v", "100 200 200"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT w FROM child WHERE parent_id = 99 UNION SELECT w FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM (SELECT w FROM child WHERE parent_id = id) s) ORDER BY v", "10 20"),
        ("SELECT v FROM parent WHERE EXISTS (WITH c AS (SELECT w FROM child WHERE parent_id = id) SELECT 1 FROM c) ORDER BY v", "10 20"),
        ("SELECT (SELECT parent_id AS id FROM child ORDER BY id DESC LIMIT 1) AS top FROM parent ORDER BY v", "2 2 2"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}

#[test]
fn should_read_the_outer_id_through_several_levels_of_subqueries() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child a WHERE EXISTS (SELECT 1 FROM child b WHERE b.parent_id = id AND b.w = a.w)) ORDER BY v", "10 20"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child a WHERE EXISTS (SELECT 1 FROM child b WHERE EXISTS (SELECT 1 FROM child c WHERE c.parent_id = id AND c.w = a.w AND c.w = b.w))) ORDER BY v", "10 20"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}

#[test]
fn should_read_the_outer_id_of_each_kind_of_relation() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("SELECT v FROM parent p WHERE EXISTS (SELECT 1 FROM child c WHERE c.parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v FROM parent AS p(id, v) WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("WITH c AS (SELECT * FROM child) SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM c WHERE parent_id = id) ORDER BY v", "10 20"),
        ("WITH p AS (SELECT * FROM parent) SELECT v FROM p WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v FROM (SELECT * FROM parent) p WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM (SELECT * FROM child) c WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v FROM parents WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT id FROM generate_series(1, 3) g(id) WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY id", "1 2"),
        ("SELECT p.v FROM parent p LEFT JOIN child c ON c.parent_id = p.id WHERE EXISTS (SELECT 1 FROM child x WHERE x.parent_id = id) ORDER BY p.v", "10 20"),
        ("SELECT v FROM parent JOIN other USING (id) WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v, w FROM parent LEFT JOIN child ON child.parent_id = parent.id AND EXISTS (SELECT 1 FROM child c WHERE c.parent_id = id AND c.w = 100) ORDER BY v", "10|100 20|- 30|-"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM upper_child WHERE parent_id = id) ORDER BY v", "10 20"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}

#[test]
fn should_read_the_outer_id_within_a_stored_view() {
    // Arrange
    let fixture = fixture();
    fixture
        .execute("CREATE VIEW linked AS SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id)")
        .expect("create view");

    // Act
    let actual = answer(&fixture, "SELECT v FROM linked ORDER BY v");

    // Assert
    assert_eq!(actual, "10 20");
}

#[test]
fn should_read_the_outer_id_through_an_index_on_the_inner_column() {
    // Arrange
    let fixture = fixture();
    fixture
        .execute("CREATE INDEX child_parent ON child (parent_id)")
        .expect("create index");
    let cases = [
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "10 20"),
        ("SELECT v FROM parent WHERE NOT EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v", "30"),
        ("SELECT (SELECT w FROM child WHERE parent_id = id) AS w FROM parent ORDER BY v", "100 200 -"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}

#[test]
fn should_prefer_a_declared_id_of_the_inner_query() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child JOIN tag ON tag.parent_id = child.parent_id WHERE id = 7) ORDER BY v", "10 20 30"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child c(id, w) WHERE id = 2 AND w = v * 10) ORDER BY v", "20"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM tag WHERE id = 7) ORDER BY v", "10 20 30"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}

#[test]
fn should_prefer_an_id_column_added_to_the_inner_table() {
    // Arrange
    let fixture = fixture();
    let query =
        "SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id) ORDER BY v";
    let before = answer(&fixture, query);

    // Act
    fixture
        .execute("ALTER TABLE child ADD COLUMN id INT")
        .expect("add column");
    let after = answer(&fixture, query);

    // Assert
    assert_eq!((before.as_str(), after.as_str()), ("10 20", ""));
}

#[test]
fn should_refuse_an_id_that_two_outer_relations_declare() {
    // Arrange
    let fixture = fixture();

    // Act
    let actual = answer(
        &fixture,
        "SELECT 1 FROM parent, other WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id)",
    );

    // Assert
    assert_eq!(actual, "42702");
}

#[test]
fn should_refuse_an_outer_id_given_an_inner_relation_of_that_name() {
    // Arrange
    // PostgreSQL reads the outer column here; Cassie cannot name it.
    let fixture = fixture();

    // Act
    let actual = answer(
        &fixture,
        "SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child AS parent WHERE parent_id = id)",
    );

    // Assert
    assert_eq!(actual, "0A000");
}

#[test]
fn should_keep_the_hidden_identity_given_no_declared_id_in_scope() {
    // Arrange
    // PostgreSQL has no such name; Cassie reads the inner row identity.
    let fixture = fixture();
    let cases = [
        ("SELECT count(*) FROM child WHERE EXISTS (SELECT 1 FROM child c WHERE c.w = child.w AND id IS NOT NULL)", "2"),
        ("SELECT v FROM parent WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = parent.id AND _id IS NOT NULL) ORDER BY v", "10 20"),
        ("SELECT count(id) FROM child", "2"),
    ];

    // Act
    let actual = cases.map(|(sql, _)| (sql, answer(&fixture, sql)));

    // Assert
    assert_eq!(actual, cases.map(|(sql, rows)| (sql, rows.to_owned())));
}
