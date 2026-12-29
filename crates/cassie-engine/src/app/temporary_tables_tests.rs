use super::{Cassie, QueryStatement};
use crate::config::CassieRuntimeConfig;
use crate::sql::ast::SelectStatement;
use crate::types::Value;
use std::cell::Cell;

// Compare live SELECT boxes at the two sides of temporary-table inspection.
// Neither marker owns the query or reads through the pointer.
thread_local! {
    static ORIGINAL: Cell<Option<*const SelectStatement>> = const { Cell::new(None) };
    static SHARED: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(in crate::app) fn observe(statement: &QueryStatement) {
    if let QueryStatement::Select(select) = statement {
        ORIGINAL.set(Some(std::ptr::from_ref(select.as_ref())));
    }
}

pub(super) fn inspect(statement: &QueryStatement) {
    if let (Some(original), QueryStatement::Select(select)) = (ORIGINAL.take(), statement) {
        SHARED.set(Some(std::ptr::eq(
            original,
            std::ptr::from_ref(select.as_ref()),
        )));
    }
}

/// Refs #1864
#[test]
fn should_inspect_the_original_select_with_a_live_temporary_table() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    for sql in [
        "BEGIN",
        "CREATE TEMP TABLE staging (id INT) ON COMMIT DELETE ROWS",
        "INSERT INTO staging VALUES (7)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    SHARED.take();

    // Act
    let result = cassie
        .execute_sql(&session, "SELECT id FROM staging", vec![])
        .unwrap();
    let shared = SHARED.take();
    cassie.execute_sql(&session, "COMMIT", vec![]).unwrap();
    let cleared = cassie
        .execute_sql(&session, "SELECT id FROM staging", vec![])
        .unwrap();

    // Assert
    assert_eq!(result.rows(), &[vec![Value::Int64(7)]]);
    assert_eq!(cleared.row_count(), 0);
    assert_eq!(shared, Some(true));
}
