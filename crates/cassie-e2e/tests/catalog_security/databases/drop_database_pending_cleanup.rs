//! A refused DROP DATABASE must leave the database's storage metadata intact.

fn cassie_with_deferred_table_drop() -> (
    cassie::app::Cassie,
    cassie::app::CassieSession,
    cassie::runtime::RunningQueryGuard,
) {
    let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
    cassie.startup().unwrap();
    let postgres = cassie.create_session("tester", Some("postgres".to_string()));
    cassie
        .execute_sql(&postgres, "CREATE DATABASE tenant_b", vec![])
        .unwrap();
    let tenant = cassie.create_session("tester", Some("tenant_b".to_string()));
    cassie
        .execute_sql(&tenant, "CREATE TABLE public.docs (title TEXT)", vec![])
        .unwrap();
    cassie
        .execute_sql(&tenant, "INSERT INTO public.docs VALUES ('a')", vec![])
        .unwrap();
    let reader = cassie.begin_schema_epoch_guard_for_diagnostics();
    cassie
        .execute_sql(&tenant, "DROP TABLE public.docs", vec![])
        .unwrap();
    (cassie, postgres, reader)
}

#[test]
fn should_keep_public_schema_in_storage_when_drop_database_is_refused() {
    // Arrange
    let (cassie, postgres, _reader) = cassie_with_deferred_table_drop();
    let owner = cassie.midge.get_database("tenant_b").unwrap().unwrap();

    // Act
    let refused = cassie
        .execute_sql(&postgres, "DROP DATABASE tenant_b", vec![])
        .expect_err("the active reader still owns the retired rows");

    // Assert
    assert_eq!(refused.sql_state(), "55P03");
    assert_eq!(cassie.midge.get_database("tenant_b").unwrap(), Some(owner));
    assert!(
        cassie
            .midge
            .list_namespaces()
            .iter()
            .any(|namespace| namespace.eq_ignore_ascii_case("tenant_b.public")),
        "refused drop must not remove the public namespace"
    );
}

#[test]
fn should_drop_database_after_deferred_cleanup_drains() {
    // Arrange
    let (cassie, postgres, reader) = cassie_with_deferred_table_drop();
    drop(reader);

    // Act
    let pending = cassie
        .execute_sql(&postgres, "DROP DATABASE tenant_b", vec![])
        .expect_err("physical cleanup is pending at the start of the command");
    let dropped = cassie.execute_sql(&postgres, "DROP DATABASE tenant_b", vec![]);

    // Assert
    assert_eq!(pending.sql_state(), "55P03");
    dropped.expect("ordinary statement completion drains the retired table for retry");
    assert!(cassie.midge.get_database("tenant_b").unwrap().is_none());
}

#[path = "concurrent_drop_cleanup.rs"]
mod concurrent_drop_cleanup;
