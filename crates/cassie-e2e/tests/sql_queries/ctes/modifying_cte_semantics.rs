//! Data-modifying WITH queries run once and atomically (#823), after the
//! PostgreSQL 18.6 oracle.

use cassie::types::Value;
use cassie_runtime::CassieError;

use crate::support_sql_fixture::sql_fixture;

fn audit_fixture(label: &str) -> crate::support_sql_fixture::SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE mc_events (id INT PRIMARY KEY, payload TEXT)",
            "CREATE TABLE mc_audit (id INT PRIMARY KEY, note TEXT)",
            "INSERT INTO mc_events VALUES (1, 'one')",
        ],
    )
}

#[test]
fn should_run_an_unreferenced_data_modifying_cte_exactly_once() {
    // Arrange
    let fixture = audit_fixture("issue-823-unreferenced-modifying-cte");

    // Act
    let counted = fixture.execute(
        "WITH logged AS (INSERT INTO mc_audit VALUES (10, 'unreferenced') RETURNING id) \
         SELECT count(*) FROM mc_events",
    );
    let audit = fixture.rows("SELECT id, note FROM mc_audit ORDER BY id");

    // Assert
    assert_eq!(
        counted
            .expect("outer query beside an unreferenced CTE")
            .rows(),
        &[vec![Value::Int64(1)]]
    );
    assert_eq!(
        audit,
        vec![vec![
            Value::Int64(10),
            Value::String("unreferenced".to_owned())
        ]]
    );
}

#[test]
fn should_discard_every_data_modifying_cte_when_a_later_one_fails() {
    // Arrange
    let fixture = audit_fixture("issue-823-modifying-cte-atomicity");

    // Act
    let failed = fixture.execute(
        "WITH first AS (INSERT INTO mc_audit VALUES (11, 'first') RETURNING id), \
              second AS (INSERT INTO mc_events VALUES (1, 'duplicate') RETURNING id) \
         SELECT 1",
    );
    let audit = fixture.rows("SELECT id FROM mc_audit ORDER BY id");

    // Assert
    assert!(
        matches!(failed, Err(CassieError::UniqueViolation { .. })),
        "the second CTE must report its 23505 duplicate key: {failed:?}"
    );
    assert_eq!(audit, Vec::<Vec<Value>>::new());
}

#[test]
fn should_read_the_columns_of_a_cte_that_returns_every_column() {
    // Arrange
    let fixture = audit_fixture("modifying-cte-returning-star");
    let both = |id: i64, text: &str| vec![vec![Value::Int64(id), Value::String(text.to_owned())]];

    // Act
    let named = fixture.rows(
        "WITH d AS (UPDATE mc_events SET payload = 'two' RETURNING *) SELECT id, payload FROM d",
    );
    let filtered = fixture.rows(
        "WITH d AS (INSERT INTO mc_audit VALUES (5, 'x'), (6, 'y') RETURNING *) \
         SELECT max(d.id), max(d.note) FROM d WHERE d.note > 'x'",
    );
    let joined = fixture.rows(
        "WITH d AS (DELETE FROM mc_audit WHERE id = 5 RETURNING *, id - 4 AS event) \
         SELECT d.id, e.payload FROM d JOIN mc_events e ON e.id = d.event",
    );
    let renamed =
        fixture.rows("WITH d(a, b) AS (DELETE FROM mc_audit RETURNING *) SELECT a, b FROM d");

    // Assert
    assert_eq!(named, both(1, "two"));
    assert_eq!(filtered, both(6, "y"));
    assert_eq!(joined, both(5, "two"));
    assert_eq!(renamed, both(6, "y"));
}

#[test]
fn should_return_every_column_of_a_named_relation() {
    // Arrange
    let fixture = audit_fixture("returning-qualified-star");
    let int = Value::Int64;
    let text = |text: &str| Value::String(text.to_owned());

    // Act
    let inserted =
        fixture.rows("INSERT INTO mc_audit AS a VALUES (1, 'x'), (2, 'y') RETURNING a.*");
    let updated =
        fixture.rows("UPDATE mc_audit SET note = 'z' WHERE id = 2 RETURNING mc_audit.*, 'k' AS k");
    let aliased = fixture.rows("UPDATE mc_audit t SET note = 'w' WHERE id = 2 RETURNING t.*");
    let target = fixture.rows(
        "UPDATE mc_audit a SET note = e.payload FROM mc_events e WHERE e.id = a.id RETURNING a.*",
    );
    let source = fixture
        .rows("DELETE FROM mc_audit a USING mc_events e WHERE e.id = a.id RETURNING e.*, a.note");
    let deleted = fixture.rows("DELETE FROM mc_audit RETURNING mc_audit.*");
    let unknown = fixture.execute("DELETE FROM mc_audit RETURNING other.*");

    // Assert
    assert_eq!(inserted, [vec![int(1), text("x")], vec![int(2), text("y")]]);
    assert_eq!(updated, [vec![int(2), text("z"), text("k")]]);
    assert_eq!(aliased, [vec![int(2), text("w")]]);
    assert_eq!(target, [vec![int(1), text("one")]]);
    assert_eq!(source, [vec![int(1), text("one"), text("one")]]);
    assert_eq!(deleted, [vec![int(2), text("w")]]);
    assert!(unknown.is_err(), "{unknown:?}");
}
