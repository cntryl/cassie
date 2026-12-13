//! A chain applies WHERE itself and hands later phases only the fields they
//! read. Each case reads a middle relation's field after the join.

use crate::types::Value;

use super::tests::fixture;

const PATHS: &str = "
    FROM chain_permissions AS p
    JOIN chain_grants AS a ON a.permission_id = p.id
    JOIN chain_group_roles AS g ON g.role_id = a.role_id
    JOIN chain_memberships AS m ON m.group_id = g.group_id
    JOIN chain_users AS u ON u.id = m.user_id";

fn run(sql: &str) -> Vec<Vec<Value>> {
    let (cassie, session) = fixture();
    let before = cassie.runtime.snapshot().read_paths;
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("chain query");
    let after = cassie.runtime.snapshot().read_paths;
    assert!(after.index_seek_scans > before.index_seek_scans);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
    result.rows().to_vec()
}

fn text(value: &str) -> Value {
    Value::String(value.into())
}

#[test]
fn should_order_chain_rows_by_a_middle_relation_field_left_out_of_the_select_list() {
    // Arrange
    let sql = format!("SELECT u.name {PATHS} WHERE p.id = 101 ORDER BY g.group_id, u.id");

    // Act
    let rows = run(&sql);

    // Assert
    assert_eq!(
        rows,
        vec![vec![text("Ada")], vec![text("Bea")], vec![text("Ada")]]
    );
}

#[test]
fn should_group_chain_rows_by_a_middle_relation_field_under_a_having_bound() {
    // Arrange
    let sql = format!(
        "SELECT g.group_id, COUNT(*) {PATHS} WHERE p.id = 101
         GROUP BY g.group_id HAVING COUNT(*) > 1 ORDER BY g.group_id"
    );

    // Act
    let rows = run(&sql);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(10), Value::Int64(2)]]);
}

#[test]
fn should_keep_only_paths_whose_middle_relation_passes_its_where_term() {
    // Arrange
    let sql = format!(
        "SELECT DISTINCT u.id, u.name {PATHS} WHERE p.id = 101 AND g.group_id >= 20 ORDER BY u.id"
    );

    // Act
    let rows = run(&sql);

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(1), text("Ada")]]);
}

#[test]
fn should_project_an_expression_over_fields_of_several_chain_relations() {
    // Arrange
    let sql = format!(
        "SELECT u.name || '@' || CAST(m.group_id AS TEXT) {PATHS} WHERE p.id = 101
         ORDER BY m.group_id, u.id"
    );

    // Act
    let rows = run(&sql);

    // Assert
    assert_eq!(
        rows,
        vec![
            vec![text("Ada@10")],
            vec![text("Bea@10")],
            vec![text("Ada@20")]
        ]
    );
}
