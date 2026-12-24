//! An older version read a bare `id` in a subquery as the hidden row identity
//! of the inner table, and a qualifier in another case as any relation of that
//! name. A stored definition that would read another column now is refused.

use cassie::types::Value;

use super::older_definitions::{
    age_procedure, age_projection, age_view, create_views, ints, state,
};
use crate::support_sql_fixture::sql_fixture;

const SETUP: &[&str] = &[
    "CREATE TABLE ot (k INT, u INT)",
    "INSERT INTO ot VALUES (1, 10), (2, 20)",
    "CREATE TABLE od2 (id INT PRIMARY KEY, u INT)",
    "INSERT INTO od2 VALUES (1, 10), (2, 20), (3, 30)",
    "CREATE TABLE \"Mix\" (u INT, v INT)",
    "CREATE TABLE mix (u INT, w INT)",
];

/// Views of which an older version read other columns.
const CHANGED: &[(&str, &str)] = &[
    ("pv1", "SELECT id FROM od2 WHERE id IN (SELECT id FROM ot)"),
    (
        "pv2",
        "SELECT id FROM od2 WHERE EXISTS (SELECT 1 FROM ot WHERE ot.k = id)",
    ),
    (
        "pv3",
        "SELECT id, (SELECT count(*) FROM ot WHERE ot.k <= id) AS c FROM od2",
    ),
    (
        "pv4",
        "SELECT v FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)",
    ),
    (
        "pv5",
        "SELECT u FROM od2 WHERE id IN (SELECT id FROM (SELECT ot.*, 2 AS id FROM ot) q)",
    ),
    (
        "pv6",
        "SELECT u FROM od2 WHERE id IN (SELECT id FROM (SELECT 2 AS \"ID\") q)",
    ),
    (
        "pv7",
        "SELECT u FROM od2 WHERE id IN (SELECT id FROM (VALUES (2)) v(id), ot)",
    ),
];

#[test]
fn should_refuse_an_older_view_whose_subquery_would_read_another_column() {
    // Arrange
    let fixture = sql_fixture("older-subquery-refused", SETUP);
    create_views(&fixture, CHANGED);
    for (name, _) in CHANGED {
        age_view(&fixture.cassie, name);
    }

    // Act
    let errors = CHANGED
        .iter()
        .map(|(name, _)| fixture.error(&format!("SELECT * FROM {name}")))
        .collect::<Vec<_>>();

    // Assert
    for ((name, _), error) in CHANGED.iter().zip(errors) {
        let message = error.to_string();
        assert_eq!(error.descriptor().sql_state, "0A000", "{name}: {message}");
        assert!(
            message.contains(name) && message.contains("older version"),
            "{name}: {message}"
        );
    }
}

#[test]
fn should_read_an_older_view_whose_subquery_reads_the_same_columns() {
    // Arrange
    let fixture = sql_fixture("older-subquery-unchanged", SETUP);
    let views = [
        (
            "s1",
            "SELECT k FROM ot WHERE EXISTS (SELECT 1 FROM od2 WHERE od2.u = ot.u)",
            "SELECT k FROM s1 ORDER BY k",
        ),
        (
            "s2",
            "SELECT id FROM od2 WHERE id IN (SELECT id FROM od2 WHERE u > 10)",
            "SELECT id FROM s2 ORDER BY id",
        ),
        (
            "s3",
            "SELECT id FROM od2 WHERE EXISTS (SELECT 1 FROM (SELECT k FROM ot) q WHERE q.k = id)",
            "SELECT id FROM s3 ORDER BY id",
        ),
    ];
    create_views(&fixture, &views.map(|(name, query, _)| (name, query)));
    for (name, _, _) in views {
        age_view(&fixture.cassie, name);
    }

    // Act
    let rows = views.map(|(name, _, read)| (name, fixture.rows(read)));

    // Assert
    assert_eq!(
        rows,
        [
            ("s1", ints(&[1, 2])),
            ("s2", ints(&[2, 3])),
            ("s3", ints(&[1, 2])),
        ]
    );
}

#[test]
fn should_refuse_an_older_procedure_whose_delete_would_match_other_rows() {
    // Arrange
    let fixture = sql_fixture("older-subquery-procedure", SETUP);
    fixture
        .execute("CREATE PROCEDURE pd1() AS 'DELETE FROM od2 WHERE id IN (SELECT id FROM ot)'")
        .expect("procedure");
    age_procedure(&fixture.cassie, "pd1");

    // Act
    let refused = state(&fixture, "CALL pd1()");
    let kept = fixture.rows("SELECT id FROM od2 ORDER BY id");

    // Assert
    assert_eq!(refused, "0A000");
    assert_eq!(kept, ints(&[1, 2, 3]));
}

#[test]
fn should_keep_the_built_rows_of_an_older_view_that_would_read_other_columns() {
    // Arrange
    let fixture = sql_fixture("older-subquery-materialized", SETUP);
    fixture
        .execute("CREATE MATERIALIZED VIEW ov AS SELECT u FROM od2 WHERE id IN (SELECT id FROM ot)")
        .expect("materialized view");
    age_projection(&fixture.cassie, "ov");

    // Act
    let refused = state(&fixture, "REFRESH MATERIALIZED VIEW ov");
    let kept: Vec<Vec<Value>> = fixture.rows("SELECT u FROM ov ORDER BY u");
    let dropped = fixture.execute("DROP MATERIALIZED VIEW ov").is_ok();

    // Assert
    assert_eq!(refused, "0A000");
    assert_eq!(kept, ints(&[10, 20, 30]));
    assert!(dropped);
}
