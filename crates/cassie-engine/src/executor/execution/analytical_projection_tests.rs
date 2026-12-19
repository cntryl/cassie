use std::cell::RefCell;
use std::sync::{mpsc, Arc, Barrier};

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::runtime::test_sync::{
    join_test_thread, recv_test, wait_for_test_barrier, TestBarrierCleanup,
};
use crate::types::Value;

const BASE_QUERY: &str = "SELECT amount + 1 FROM analytical_source ORDER BY amount";

thread_local! {
    static AFTER_OUTPUT_SELECTION: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
}

pub(super) fn after_output_selection() {
    let callback = AFTER_OUTPUT_SELECTION.with(|slot| slot.borrow_mut().take());
    if let Some(callback) = callback {
        callback();
    }
}

fn analytical_fixture() -> (Arc<Cassie>, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("in-memory Cassie"));
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("setup", None);
    for sql in [
        "CREATE TABLE analytical_source (amount INT)",
        "INSERT INTO analytical_source VALUES (10)",
        "CREATE MATERIALIZED PROJECTION analytical_output WITH (analytical = true) \
         AS SELECT amount FROM analytical_source",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    (cassie, session)
}

#[test]
fn should_keep_the_selected_analytical_output_typed_while_refresh_replaces_it() {
    // Arrange
    let (cassie, _) = analytical_fixture();
    let (selected_tx, selected_rx) = mpsc::channel();
    let dropped = Arc::new(Barrier::new(2));
    let resume_refresh = Arc::new(Barrier::new(2));
    let mut cleanup = TestBarrierCleanup::arm([Arc::clone(&dropped), Arc::clone(&resume_refresh)]);

    // Act
    let reader = {
        let cassie = Arc::clone(&cassie);
        let dropped = Arc::clone(&dropped);
        std::thread::spawn(move || {
            AFTER_OUTPUT_SELECTION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    selected_tx
                        .send(())
                        .expect("reader selected analytical output");
                    wait_for_test_barrier(&dropped, "analytical output removed");
                }));
            });
            let reader = cassie.create_session("reader", None);
            cassie
                .execute_sql(&reader, BASE_QUERY, vec![])
                .map(|result| result.rows().to_vec())
        })
    };
    let () = recv_test(
        &selected_rx,
        "reader selected analytical output before dispatch",
    );
    let refresh_barrier = Arc::clone(&resume_refresh);
    let refresher = std::thread::spawn(move || {
        crate::executor::set_materialized_projection_replace_barriers(
            Some(dropped),
            Some(refresh_barrier),
        );
        let refresh = cassie.create_session("refresh", None);
        cassie.execute_sql(
            &refresh,
            "REFRESH MATERIALIZED PROJECTION analytical_output",
            vec![],
        )
    });
    let rows = join_test_thread(reader, "read through the selected output during refresh");
    wait_for_test_barrier(&resume_refresh, "finish refresh");
    cleanup.disarm();
    join_test_thread(refresher, "refresh analytical output").expect("refresh succeeds");

    // Assert
    assert_eq!(
        rows.expect("selected query remains readable during output replacement"),
        vec![vec![Value::Int64(11)]]
    );
}

#[test]
fn should_route_an_uncontended_covered_expression_to_its_analytical_output() {
    // Arrange
    let (cassie, session) = analytical_fixture();
    let before = cassie
        .runtime()
        .snapshot()
        .projections
        .mixed_execution_optimized;

    // Act
    let result = cassie
        .execute_sql(&session, BASE_QUERY, vec![])
        .expect("covered query");
    let projection = cassie.runtime().snapshot().projections;

    // Assert
    assert_eq!(result.rows(), &[vec![Value::Int64(11)]]);
    assert_eq!(projection.mixed_execution_optimized, before + 1);
    assert_eq!(projection.last_state, "optimized");
    assert!(projection.last_projection.ends_with("analytical_output"));
}

#[test]
fn should_restore_the_analytical_descriptor_after_a_nested_scope_fails() {
    use crate::catalog::Catalog;
    use crate::types::{DataType, Schema};
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;
    use cassie_storage::row_blob::RowSchema;

    // Arrange
    let catalog = Catalog::new();
    let alias = catalog.clone();
    let other = Catalog::new();
    let name = "internal_projection_output";
    catalog.register_collection(name, vec![("amount".to_owned(), DataType::Int)]);
    other.register_collection(name, vec![("amount".to_owned(), DataType::Text)]);
    let config = CassieRuntimeConfig::default();
    let controls = QueryExecutionControls::from_limits(&config.limits, std::time::Instant::now());
    let scoped = |data_type| {
        let schema: Schema = [("amount".to_owned(), data_type)].into_iter().collect();
        RowSchema::from_schema(&schema)
    };
    let column_type = |catalog: &Catalog| {
        catalog.get_schema(name).expect("schema").fields[0]
            .data_type
            .clone()
    };

    // Act
    let outer = catalog
        .admit_analytical_output_schema(
            name,
            super::active_descriptor_fields(&scoped(DataType::Int)),
            &controls,
        )
        .expect("admit outer descriptor")
        .expect("matched outer descriptor");
    let outer: Result<(), CassieError> = outer.dispatch(|| {
        assert_eq!(column_type(&alias), DataType::Int);
        assert_eq!(column_type(&other), DataType::Text);
        catalog.register_collection(name, vec![("amount".to_owned(), DataType::Boolean)]);
        let inner = alias
            .admit_analytical_output_schema(
                name,
                super::active_descriptor_fields(&scoped(DataType::Boolean)),
                &controls,
            )
            .expect("admit inner descriptor")
            .expect("matched inner descriptor");
        let inner: Result<(), CassieError> = inner.dispatch(|| {
            assert_eq!(column_type(&catalog), DataType::Boolean);
            Err(CassieError::Execution("nested query failed".to_owned()))
        });
        assert!(inner.is_err());
        assert_eq!(column_type(&alias), DataType::Int);
        Err(CassieError::Execution("outer query failed".to_owned()))
    });

    // Assert
    assert!(outer.is_err());
    assert_eq!(column_type(&alias), DataType::Boolean);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_descriptor_memory_before_handing_off_an_analytical_output() {
    use crate::app::{StatementDataRead, StatementReadScope};
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;
    use std::{cell::Cell, collections::HashMap, rc::Rc, time::Instant};

    // Arrange
    let (cassie, session) = analytical_fixture();
    let config = CassieRuntimeConfig::default();
    let controls = QueryExecutionControls::from_limits(&config.limits, Instant::now());
    let statement = crate::sql::parse_statement(BASE_QUERY).expect("covered SELECT");
    let plan = super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
        .expect("bound analytical plan");
    let snapshot = StatementDataRead::capture(&cassie.midge, &cassie.default_database, &controls)
        .expect("statement Data snapshot");
    let read = StatementReadScope::enter(Some(&snapshot));
    let available = controls.query_memory_budget_bytes - controls.current_query_memory_bytes();
    let occupied = controls
        .reserve_query_memory(available)
        .expect("fill query budget");
    let dispatched = Rc::new(Cell::new(false));
    let seen = Rc::clone(&dispatched);
    AFTER_OUTPUT_SELECTION.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || seen.set(true)));
    });
    let functions = HashMap::new();
    let env = super::super::plan_execution_env_with_parameter_oids(
        &cassie,
        Some(&session),
        &functions,
        &[],
        &[],
        &controls,
    );

    // Act
    let result =
        super::try_execute_analytical_projection(&env, &plan, &mut super::CteContext::new());
    AFTER_OUTPUT_SELECTION.with(|slot| slot.borrow_mut().take());
    let remaining = controls.current_query_memory_bytes();
    drop(occupied);
    drop(read);
    drop(snapshot);

    // Assert
    assert!(matches!(
        result,
        Err(super::QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert!(!dispatched.get());
    assert_eq!(remaining, controls.query_memory_budget_bytes);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_use_the_base_table_when_the_analytical_output_proof_is_unreadable() {
    use cassie_storage::adapter::StorageFamily;

    // Arrange
    let (cassie, session) = analytical_fixture();
    let projection = cassie
        .catalog
        .get_materialized_projection("analytical_output")
        .expect("analytical projection");
    let output = cassie.midge.canonical_collection_name(
        projection
            .active_output_collection()
            .expect("active output"),
    );
    let parts = crate::catalog::scope::split_identifier_path(&output).expect("output name");
    let parts = parts.iter().map(String::as_bytes).collect::<Vec<_>>();
    let key = cassie_storage::key_codec::encode_key(b"row-schema", &parts);
    cassie
        .midge
        .raw_put(StorageFamily::Data, &key, b"invalid row descriptor")
        .expect("write unreadable output proof");
    assert!(matches!(
        cassie.midge.row_schema(&output),
        Err(cassie_storage::StorageError::Parse(_))
    ));

    // Act
    let rows = cassie.execute_sql(&session, BASE_QUERY, vec![]);
    let metrics = cassie.runtime().snapshot().projections;

    // Assert
    assert_eq!(
        rows.expect("authoritative base result").rows(),
        &[vec![Value::Int64(11)]]
    );
    assert_eq!(metrics.last_fallback_reason, "stale-or-unverified");
}
