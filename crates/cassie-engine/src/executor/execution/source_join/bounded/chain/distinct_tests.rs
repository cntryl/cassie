//! Work below the final DISTINCT, including duplicate paths in both directions.

use super::{fixture, Cassie, CassieSession, Value, FORWARD, REVERSE};

fn repeated_paths() -> (Cassie, CassieSession) {
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "INSERT INTO chain_group_roles VALUES (10, 40)",
            vec![],
        )
        .expect("role 40 reached twice and group 10 reached twice");
    (cassie, session)
}

#[test]
fn should_expand_each_distinct_step_key_once_in_both_directions() {
    for (sql, expected) in [
        (FORWARD, [(101, "read"), (102, "list")]),
        (REVERSE, [(1, "Ada"), (2, "Bea")]),
    ] {
        // Arrange
        let (cassie, session) = repeated_paths();
        let before = cassie.runtime.snapshot();

        // Act
        let result = cassie
            .execute_sql(&session, sql, vec![])
            .expect("distinct paths");
        let after = cassie.runtime.snapshot();

        // Assert
        assert_eq!(
            result.rows(),
            &expected.map(|(id, name)| vec![Value::Int64(id), Value::String(name.into())])
        );
        assert_eq!(after.joins.last_strategy, "indexed_join_chain");
        // One anchor, one first probe, then two probes at each of three steps.
        assert_eq!(
            after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
            8
        );
        assert_eq!(
            after.joins.right_input_rows_total - before.joins.right_input_rows_total,
            10
        );
        assert_eq!(
            after.joins.output_rows_total - before.joins.output_rows_total,
            2
        );
    }
}

#[test]
fn should_seek_both_grant_keys_before_visiting_the_selected_permission() {
    for (predicate, granted) in [("101 = p.id", true), ("p.id = 103", false)] {
        // Arrange
        let (cassie, session) = repeated_paths();
        let sql = FORWARD.replace("WHERE u.id = 1", &format!("WHERE u.id = 1 AND {predicate}"));
        let before = cassie.runtime.snapshot();

        // Act
        let result = cassie
            .execute_sql(&session, &sql, vec![])
            .expect("permission check");
        let after = cassie.runtime.snapshot();

        // Assert
        let expected = granted.then(|| vec![Value::Int64(101), Value::String("read".into())]);
        assert_eq!(result.rows(), expected.as_slice());
        // Two memberships and three assignments, plus two exact grants and
        // one terminal hit only for the granted permission.
        assert_eq!(
            after.joins.right_input_rows_total - before.joins.right_input_rows_total,
            if granted { 8 } else { 5 }
        );
        assert_eq!(
            after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
            if granted { 7 } else { 6 }
        );
    }
}

#[test]
fn should_preserve_observable_join_paths() {
    // Arrange
    let (cassie, session) = repeated_paths();
    let select = "SELECT DISTINCT p.id, p.code";
    let count = FORWARD
        .replace(select, "SELECT DISTINCT COUNT(*)")
        .replace("ORDER BY p.id, p.code", "");
    let group = FORWARD.replace("p.id, p.code", "g.group_id, p.id");

    // Act
    let all = cassie
        .execute_sql(&session, &FORWARD.replace("DISTINCT ", ""), vec![])
        .expect("all paths");
    let counted = cassie
        .execute_sql(&session, &count, vec![])
        .expect("count paths");
    let grouped = cassie
        .execute_sql(&session, &group, vec![])
        .expect("group and permission");

    // Assert
    assert_eq!(all.row_count(), 5);
    assert_eq!(counted.rows(), &[vec![Value::Int64(5)]]);
    assert_eq!(
        grouped.rows(),
        &[(10, 101), (10, 102), (20, 101), (20, 102)]
            .map(|(id, grant)| vec![Value::Int64(id), Value::Int64(grant)])
    );
}

#[test]
fn should_preserve_paths_when_a_later_probe_reads_an_earlier_alias() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT DISTINCT u.name FROM chain_memberships AS m
        JOIN chain_group_roles AS g ON g.group_id = m.group_id
        JOIN chain_users AS u ON u.id = m.user_id
        WHERE m.group_id = 10 ORDER BY u.name";

    // Act
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("branching path");

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::String("Ada".into())],
            vec![Value::String("Bea".into())]
        ]
    );
}

#[test]
fn should_keep_every_nonunique_payload_for_the_exact_join_field() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE final_labels (k INT, kind INT, label TEXT)",
        "CREATE INDEX labels_by_k ON final_labels (k)",
        "INSERT INTO final_labels VALUES (101, 1, 'a'), (101, 1, 'b'), (101, 2, 'c'), (NULL, 1, 'd')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("labels");
    }
    let sql = "SELECT DISTINCT l.label FROM chain_grants AS a
        JOIN chain_permissions AS p ON p.id = a.permission_id
        JOIN final_labels AS l ON l.k = p.id
        WHERE a.role_id >= 30 AND l.kind = 1 ORDER BY l.label";

    // Act
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("nonunique key");

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::String("a".into())],
            vec![Value::String("b".into())]
        ]
    );
}

#[test]
fn should_reject_other_terminal_keys_without_binding_an_unrelated_index_suffix() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE links (parent INT NOT NULL, seq INT NOT NULL, permission INT, PRIMARY KEY(parent, seq))",
        "INSERT INTO links VALUES (1, 1, 101), (1, 2, 102), (1, 3, NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("links");
    }
    let sql = "SELECT DISTINCT p.code FROM chain_users AS u
        JOIN links AS l ON u.id = l.parent
        JOIN chain_permissions AS p ON l.permission = p.id
        WHERE u.id = 1 AND p.id = 102";
    let before = cassie.runtime.snapshot();

    // Act
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("mismatched suffix");
    let after = cassie.runtime.snapshot();

    // Assert
    assert_eq!(result.rows(), &[vec![Value::String("list".into())]]);
    assert_eq!(
        after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
        3
    );
    assert_eq!(
        after.joins.right_input_rows_total - before.joins.right_input_rows_total,
        4
    );
}

#[test]
fn should_discharge_distinct_after_ordering_by_the_second_projected_column() {
    // Arrange
    let (cassie, session) = repeated_paths();
    let sql = REVERSE
        .replace("u.id, u.name", "u.name, u.id")
        .replace("ORDER BY u.name, u.id", "ORDER BY u.id DESC, u.name");

    // Act
    let result = cassie.execute_sql(&session, &sql, vec![]).expect("query");

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::String("Bea".into()), Value::Int64(2)],
            vec![Value::String("Ada".into()), Value::Int64(1)],
        ]
    );
    assert_eq!(
        crate::executor::typed_batch::relational_diagnostics::last_path(),
        Some(("distinct", "verified_terminal_order"))
    );
}

#[test]
fn should_use_generic_distinct_when_the_terminal_key_is_omitted() {
    // Arrange
    let (cassie, session) = repeated_paths();
    cassie
        .execute_sql(
            &session,
            "UPDATE chain_users SET name = 'Ada' WHERE id = 2",
            vec![],
        )
        .expect("repeated payload");
    let sql = REVERSE.replace("u.id, u.name", "u.name");

    // Act
    let result = cassie.execute_sql(&session, &sql, vec![]).expect("query");

    // Assert
    assert_eq!(result.rows(), &[vec![Value::String("Ada".into())]]);
    assert_eq!(
        crate::executor::typed_batch::relational_diagnostics::last_path(),
        Some(("distinct", "bounded_semantic_keys"))
    );
}

#[test]
fn should_keep_generic_distinct_for_a_nonunique_terminal_index() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE final_names (k INT NOT NULL, label TEXT NOT NULL)",
        "CREATE INDEX names_by_key ON final_names (k)",
        "INSERT INTO final_names VALUES (101, 'one'), (102, 'two')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    let sql = "SELECT DISTINCT l.k, l.label
        FROM chain_grants AS a
        JOIN chain_permissions AS p ON p.id = a.permission_id
        JOIN final_names AS l ON l.k = p.id
        WHERE a.role_id = 30 ORDER BY l.k, l.label";

    // Act
    let result = cassie.execute_sql(&session, sql, vec![]).expect("query");

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![Value::Int64(101), Value::String("one".into())],
            vec![Value::Int64(102), Value::String("two".into())],
        ]
    );
    assert_eq!(
        crate::executor::typed_batch::relational_diagnostics::last_path(),
        Some(("distinct", "bounded_semantic_keys"))
    );
}
