//! Output columns are derived once per shared plan and catalog binding revision.

use std::collections::HashMap;
use std::sync::Arc;

use super::{select_result_shape, shared_select_result_shape};
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::planner::physical::PhysicalPlan;

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let created = cassie.execute_sql(
        &session,
        "CREATE TABLE shape_rows (id INT, title TEXT)",
        vec![],
    );
    assert!(created.is_ok(), "create table");
    (cassie, session)
}

fn plan(cassie: &Cassie, session: &CassieSession, sql: &str) -> Arc<PhysicalPlan> {
    let parsed = crate::sql::parse_statement(sql).expect("parse");
    cassie
        .compile_physical_plan(parsed, Some(session), None)
        .unwrap_or_else(|_| panic!("compile plan: {sql}"))
}

fn names(shape: &super::SelectResultShape) -> Vec<String> {
    shape
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect()
}

#[test]
fn should_reuse_output_columns_for_a_shared_plan() {
    // Arrange
    let (cassie, session) = fixture();
    let plan = plan(&cassie, &session, "SELECT id, title FROM shape_rows");

    // Act
    let first = shared_select_result_shape(&cassie, &plan, &HashMap::new());
    let second = shared_select_result_shape(&cassie, &plan, &HashMap::new());

    // Assert
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(names(&first), ["id", "title"]);
}

#[test]
fn should_rederive_output_columns_after_the_catalog_changes() {
    // Arrange
    let (cassie, session) = fixture();
    let plan = plan(&cassie, &session, "SELECT * FROM shape_rows");
    let before = shared_select_result_shape(&cassie, &plan, &HashMap::new());
    let altered = cassie.execute_sql(
        &session,
        "ALTER TABLE shape_rows ADD COLUMN body TEXT",
        vec![],
    );
    assert!(altered.is_ok(), "alter table");

    // Act
    let after = shared_select_result_shape(&cassie, &plan, &HashMap::new());

    // Assert
    let derived = select_result_shape(&cassie, &plan, &HashMap::new());
    assert!(!Arc::ptr_eq(&before, &after));
    assert_eq!(names(&after), names(&derived));
}

#[test]
fn should_not_carry_output_columns_into_a_cloned_plan() {
    // Arrange
    let (cassie, session) = fixture();
    let plan = plan(&cassie, &session, "SELECT id FROM shape_rows");
    let original = shared_select_result_shape(&cassie, &plan, &HashMap::new());

    // Act
    let cloned = Arc::new(PhysicalPlan::clone(&plan));
    let copy = shared_select_result_shape(&cassie, &cloned, &HashMap::new());

    // Assert
    assert!(!Arc::ptr_eq(&original, &copy));
    assert_eq!(names(&copy), ["id"]);
}
