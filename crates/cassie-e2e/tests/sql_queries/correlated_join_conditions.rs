//! `EXISTS` over a join whose condition reads the row around the subquery.

use cassie::types::Value;
use cassie_test_support::support_sql_fixture::{sql_fixture_with_config, SqlFixture};

fn fixture(name: &str) -> SqlFixture {
    sql_fixture_with_config(
        name,
        &[
            "CREATE TABLE o (id INT PRIMARY KEY, k TEXT)",
            "CREATE TABLE p (k TEXT, part INT, v INT)",
            "CREATE TABLE b (k TEXT, part INT, v INT)",
            "CREATE INDEX p_k ON p (k)",
            "CREATE INDEX b_k ON b (k)",
            "INSERT INTO o VALUES (1, 'both'), (2, 'only p'), (3, 'only b'), (4, NULL), \
             (5, 'other part')",
            "INSERT INTO p VALUES ('both', 1, 1), ('both', 2, 2), ('only p', 1, 1), (NULL, 1, 1), \
             ('other part', 1, 1)",
            "INSERT INTO b VALUES ('both', 1, 1), ('only b', 1, 1), (NULL, 1, 1), \
             ('other part', 2, 1)",
        ],
        cassie::config::CassieRuntimeConfig::default(),
    )
}

fn ids(fixture: &SqlFixture, condition: &str) -> Vec<i64> {
    let sql = format!("SELECT o.id FROM o WHERE {condition} ORDER BY o.id");
    let rows = fixture.rows(&sql);
    rows.iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(id)] => *id,
            other => panic!("{other:?}"),
        })
        .collect()
}

/// Refs #2986.
#[test]
fn should_answer_exists_alike_wherever_an_inner_join_names_the_outer_row() {
    // Arrange
    let fixture = fixture("exists_join_condition_places");
    let places = [
        "p JOIN b ON b.k = p.k AND b.part = p.part WHERE p.k = o.k",
        "p JOIN b ON b.k = o.k AND b.part = p.part WHERE p.k = o.k",
        "p JOIN b ON b.k = o.k AND p.k = o.k AND b.part = p.part",
        "p CROSS JOIN b WHERE b.k = o.k AND p.k = o.k AND b.part = p.part",
    ];

    // Act
    let found = places.map(|from| ids(&fixture, &format!("EXISTS (SELECT 1 FROM {from})")));
    let missing = places.map(|from| ids(&fixture, &format!("NOT EXISTS (SELECT 1 FROM {from})")));

    // Assert
    assert_eq!(found, [[1]; 4]);
    assert_eq!(missing, [[2, 3, 4, 5]; 4]);
}

/// Refs #2986.
#[test]
fn should_keep_unmatched_rows_when_an_outer_join_names_the_outer_row() {
    // Arrange
    let fixture = fixture("exists_outer_join_condition");

    // Act
    let left = ids(
        &fixture,
        "EXISTS (SELECT 1 FROM p LEFT JOIN b ON b.k = o.k AND b.part = p.part \
         WHERE p.k = o.k AND b.k IS NULL)",
    );
    let sums = fixture.rows(
        "SELECT o.id, (SELECT sum(p.v) FROM p JOIN b ON b.k = o.k WHERE p.k = o.k) FROM o \
         ORDER BY o.id",
    );

    // Assert
    assert_eq!(left, [1, 2, 5]);
    let sums = sums.iter().map(|row| row[1].clone()).collect::<Vec<_>>();
    assert_eq!(
        sums,
        [
            Value::Int64(3),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Int64(1)
        ]
    );
}
