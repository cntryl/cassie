//! Count actual row qualification, including fallback from a compact step.
use std::cell::Cell;

use super::tests::{fixture, REVERSE};
use super::Value;

thread_local! {
    static QUALIFICATIONS: Cell<usize> = const { Cell::new(0) };
    static OWNED_REQUESTS: Cell<usize> = const { Cell::new(0) };
    static OWNED_IDS: Cell<usize> = const { Cell::new(0) };
    static ALIAS_BUILDS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn owned_request() {
    OWNED_REQUESTS.set(OWNED_REQUESTS.get() + 1);
}

pub(super) fn owned_id() {
    OWNED_IDS.set(OWNED_IDS.get() + 1);
}

pub(super) fn alias_build() {
    ALIAS_BUILDS.set(ALIAS_BUILDS.get() + 1);
}

fn work() -> (usize, usize, usize) {
    (OWNED_REQUESTS.take(), OWNED_IDS.take(), ALIAS_BUILDS.take())
}

/// Refs #1864
#[test]
fn should_reuse_borrowed_id_visits_with_one_terminal_shape_per_execution() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.runtime.snapshot().read_paths;
    work();

    // Act
    let first = cassie
        .execute_sql(&session, REVERSE, vec![])
        .expect("first");
    let cold = work();
    let second = cassie
        .execute_sql(&session, REVERSE, vec![])
        .expect("repeat");
    let warm = work();
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        first.rows(),
        &[
            vec![Value::Int64(1), Value::String("Ada".into())],
            vec![Value::Int64(2), Value::String("Bea".into())],
        ]
    );
    assert_eq!(first.rows(), second.rows());
    assert_eq!(after.index_seek_scans - before.index_seek_scans, 16);
    assert_eq!(cold, (0, 0, 1));
    assert_eq!(warm, (0, 0, 1));
}

/// Refs #1864
#[test]
fn should_share_a_wide_terminal_lookup_across_qualified_and_renamed_outputs() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE wide_labels (k INT, a INT, b TEXT, c INT, d TEXT, e INT, f TEXT)",
        "CREATE INDEX wide_labels_k ON wide_labels (k)",
        "INSERT INTO wide_labels VALUES (101, 3, 'x', 2, 'y', 1, NULL), (101, 1, NULL, 2, 'z', 3, 'late')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let sql = "SELECT DISTINCT t.f AS tail, t.k, t.b, t.a, t.c, t.d, t.e
        FROM chain_users AS u JOIN chain_memberships AS m ON m.user_id = u.id
        JOIN chain_group_roles AS g ON g.group_id = m.group_id
        JOIN chain_grants AS a ON a.role_id = g.role_id
        JOIN chain_permissions AS p ON p.id = a.permission_id
        JOIN wide_labels AS t ON t.k = p.id
        WHERE u.id = 1 ORDER BY t.a";
    work();

    // Act
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("wide join");
    let (_, _, aliases) = work();

    // Assert
    assert_eq!(aliases, 1);
    assert_eq!(
        result.rows(),
        &[
            vec![
                Value::String("late".into()),
                Value::Int64(101),
                Value::Null,
                Value::Int64(1),
                Value::Int64(2),
                Value::String("z".into()),
                Value::Int64(3)
            ],
            vec![
                Value::Null,
                Value::Int64(101),
                Value::String("x".into()),
                Value::Int64(3),
                Value::Int64(2),
                Value::String("y".into()),
                Value::Int64(1)
            ],
        ]
    );
}

pub(super) fn qualified() {
    QUALIFICATIONS.set(QUALIFICATIONS.get() + 1);
}

#[test]
fn should_qualify_only_the_driver_on_a_proven_reverse_chain() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = REVERSE.replace(
        "SELECT DISTINCT u.id, u.name",
        "SELECT DISTINCT u.name AS display_name, u.id",
    );
    let before = cassie.runtime.snapshot();
    QUALIFICATIONS.set(0);

    // Act
    let result = cassie.execute_sql(&session, &sql, vec![]).expect("reverse");
    let after = cassie.runtime.snapshot();

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::String("Ada".into()), Value::Int64(1)],
            vec![Value::String("Bea".into()), Value::Int64(2)]
        ]
    );
    assert_eq!(after.joins.last_strategy, "indexed_join_chain");
    // Two grants, two assignments, three memberships, two terminal users.
    assert_eq!(
        after.joins.right_input_rows_total - before.joins.right_input_rows_total,
        9
    );
    assert_eq!(QUALIFICATIONS.take(), 1);
}

#[test]
fn should_follow_nullable_links_by_stored_field_name() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE links (dest INT, parent INT)",
        "CREATE INDEX links_by_parent ON links (parent)",
        "CREATE TABLE target_map (target INT, id INT PRIMARY KEY)",
        "CREATE TABLE labels (label TEXT, target INT)",
        "CREATE INDEX labels_by_target ON labels (target)",
        "INSERT INTO links VALUES (7, 1), (NULL, 1), (7, 1), (3, 2)",
        "INSERT INTO target_map VALUES (12, 7)",
        "INSERT INTO labels VALUES ('one', 12), ('two', 12), (NULL, 12), ('other', 3)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    let sql = "SELECT DISTINCT t.target, t.label FROM chain_users AS u
        JOIN links AS l ON l.parent = u.id
        JOIN target_map AS m ON m.id = l.dest
        JOIN labels AS t ON t.target = m.target
        WHERE u.id = 1 ORDER BY t.target, t.label NULLS LAST";
    let before = cassie.runtime.snapshot();
    QUALIFICATIONS.set(0);

    // Act
    let result = cassie.execute_sql(&session, sql, vec![]).expect("labels");
    let after = cassie.runtime.snapshot();

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::Int64(12), Value::String("one".into())],
            vec![Value::Int64(12), Value::String("two".into())],
            vec![Value::Int64(12), Value::Null],
        ]
    );
    // Only the unique map lookup enables probe reuse. Three link rows
    // reach one map row, then all three labels under its nonunique key.
    assert_eq!(
        after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
        4
    );
    assert_eq!(
        after.joins.right_input_rows_total - before.joins.right_input_rows_total,
        7
    );
    assert_eq!(QUALIFICATIONS.take(), 1);
}

#[test]
fn should_qualify_each_filtered_hit_before_following_its_key() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = REVERSE.replace("WHERE p.id = 101", "WHERE p.id = 101 AND m.group_id = 20");
    QUALIFICATIONS.set(0);

    // Act
    let result = cassie.execute_sql(&session, &sql, vec![]).expect("filter");

    // Assert
    assert_eq!(
        result.rows(),
        &[vec![Value::Int64(1), Value::String("Ada".into())]]
    );
    // The anchor and all three membership rows still need their WHERE check.
    assert_eq!(QUALIFICATIONS.take(), 4);
}

#[test]
fn should_carry_only_the_projected_integer_link() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE connections (id INT PRIMARY KEY, src INT, dst INT)",
        "CREATE INDEX connections_by_src ON connections (src)",
        "INSERT INTO connections VALUES (3, 1, 2), (4, 1, NULL), (5, 2, 3)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    let sql = "SELECT DISTINCT n.id, n.name FROM chain_users AS u
        JOIN connections AS c ON c.src = u.id
        JOIN chain_users AS n ON n.id = c.dst
        WHERE u.id = 1 ORDER BY n.id, n.name";
    QUALIFICATIONS.set(0);

    // Act
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("connections");

    // Assert
    assert_eq!(
        result.rows(),
        &[vec![Value::Int64(2), Value::String("Bea".into())]]
    );
    assert_eq!(QUALIFICATIONS.take(), 1);
}

#[test]
fn should_decline_projected_integer_shortcuts_for_ambiguous_values() {
    use cassie_storage::adapter::ProvenValue;
    use serde_json::json;

    // Arrange
    let payload = json!({"old_dst": 3, "DST": 9, "text": "1", "float": 2.0,
        "large": u64::MAX, "absent": null, "key": -5});
    let names = ["dst", "text", "float", "large", "absent", "key"];

    // Act
    let read = names.map(|name| super::compact::projected_integer(&payload, name));

    // Assert
    assert_eq!(
        read,
        [
            None,
            None,
            None,
            None,
            Some(ProvenValue::Null),
            Some(ProvenValue::Integer(-5))
        ]
    );
}
