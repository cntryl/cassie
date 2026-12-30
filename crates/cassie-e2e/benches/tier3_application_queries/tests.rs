//! Small correctness checks shared with the embedded application diagnostic.

#[path = "classify.rs"]
mod classify;
#[path = "fixture.rs"]
mod fixture;
#[path = "observation.rs"]
mod observation;
#[path = "../tier3_system_typed_primitive/sales_counter_dispatch.rs"]
mod sales_counter_dispatch;
#[path = "work.rs"]
mod work;

use crate::fixture_dir;
use cassie::runtime::RuntimeMetricsSnapshot;
use cassie_core::request::RequestMemory;
use fixture::{select, Database, Workload};
use serde_json::json;

/// Refs #1869.
#[test]
fn should_select_only_manual_full_tier3_sales_counter_dispatch() {
    // Arrange
    let manual = "workflow_dispatch";
    let tiers = "Bench Tiers 1–3";
    let full_tier3: &[u8] = br#"{"inputs":{"tier":"tier3","profile":"full"}}"#;
    let full_all: &[u8] = br#"{"inputs":{"tier":"all","profile":"full"}}"#;
    let standard_tier3: &[u8] = br#"{"inputs":{"tier":"tier3","profile":"standard"}}"#;
    let cases = [
        (manual, tiers, "full", full_tier3, true),
        ("schedule", tiers, "full", b"", false),
        (manual, "Bench Smoke", "full", b"", false),
        (manual, tiers, "standard", b"", false),
        (manual, tiers, "full", full_all, false),
        (manual, tiers, "full", standard_tier3, false),
        (manual, tiers, "full", b"{}", false),
    ];

    // Act
    let selected = cases.map(|(event, workflow, profile, payload, _)| {
        sales_counter_dispatch::selects(event, workflow, profile, None, || payload)
            .expect("valid dispatch event")
    });

    // Assert
    assert_eq!(selected, cases.map(|(_, _, _, _, expected)| expected));
}

/// Refs #1870
#[test]
fn should_limit_rowstore_diagnostic_to_named_full_dispatch() {
    // Arrange
    let owner = "tier3_system_typed_primitive";
    let cases = [
        (Some(owner), true),
        (Some("tier3_system_query"), false),
        (Some(""), false),
        (None, false),
    ];

    // Act
    let selected = cases.map(|(requested_owner, _)| {
        let mut inputs = json!({"tier": "tier3", "profile": "full"});
        if let Some(requested_owner) = requested_owner {
            inputs["owner"] = json!(requested_owner);
        }
        sales_counter_dispatch::selects(
            "workflow_dispatch",
            "Bench Tiers 1–3",
            "full",
            Some(owner),
            || serde_json::to_vec(&json!({"inputs": inputs})).expect("encode dispatch event"),
        )
        .expect("valid dispatch event")
    });

    // Assert
    assert_eq!(selected, cases.map(|(_, expected)| expected));
}

#[test]
fn should_encode_each_fixture_digest_byte_with_two_lowercase_digits() {
    // Arrange
    let input = b"abc";

    // Act
    let encoded = fixture::sha256(input);

    // Assert
    assert_eq!(
        encoded,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

fn tiny() -> Workload {
    serde_json::from_value(json!({
        "name": "orders",
        "tables": [{
            "name": "items",
            "columns": "id INTEGER PRIMARY KEY, label TEXT",
            "indexes": [],
            "rows": [[1, "Sam's"], [2, null]],
        }],
        "queries": [
            {"name": "detail", "sql": "SELECT id,label FROM items ORDER BY id",
             "expected": [[1, "Sam's"], [2, null]]},
            {"name": "unbalanced_journals", "sql": "SELECT id FROM items WHERE id < 0",
             "expected": []},
        ],
    }))
    .expect("tiny application fixture")
}

/// Refs #1864, #1851
#[test]
fn should_separate_the_checked_request_from_the_planned_sql() {
    // Arrange
    let workload = tiny();
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let query = &workload.queries[0];
    let before = db.cassie.runtime().snapshot().query.count;

    // Act
    let receipt = observation::receipt(&db, &workload.name, query, 0);

    // Assert
    assert_eq!(receipt["event"], "query_observation");
    for phase in ["first_execution", "execution"] {
        let execution = &receipt[phase];
        assert_eq!(execution["verified_rows"], 2);
        assert_eq!(execution["work"]["query"]["count"], 1);
        assert_eq!(execution["work"]["execution_result_cache"]["hits"], 0);
        assert_eq!(execution["work"]["query_memory"]["after_drop_bytes"], 0);
        assert_eq!(execution["typed_profile"]["omitted_events"], 0);
    }
    assert_eq!(receipt["planned"]["source"], "EXPLAIN");
    assert!(receipt["planned"]["plan"]["summary"]["access_path"].is_string());
    assert!(receipt["planned"]["plan"]["analyze"].is_null());
    assert_eq!(db.cassie.runtime().snapshot().query.count - before, 3);
    assert!(receipt.get("samples_ns").is_none());
}

#[test]
fn should_require_an_exclusive_embedded_observation_mode() {
    // Arrange
    let enabled = Some("1");

    // Act
    let selected = observation::enabled(enabled, false, false);
    let wire = observation::enabled(enabled, true, false);
    let profiled = observation::enabled(enabled, false, true);
    let default = observation::enabled(None, true, true);

    // Assert
    assert_eq!(selected, Ok(true));
    assert!(wire.is_err());
    assert!(profiled.is_err());
    assert_eq!(default, Ok(false));
}

#[test]
fn should_require_a_selected_query_before_seeding_a_database() {
    // Arrange
    let mut other = tiny();
    other.name = "other".to_owned();

    // Act
    let selected = select(vec![tiny(), other], Some("orders/detail")).expect("selected");
    let missing = select(vec![tiny()], Some("unknown"));
    let blank = select(vec![tiny()], Some(""));
    let all = select(vec![tiny()], None).expect("default selection");

    // Assert
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "orders");
    assert_eq!(selected[0].queries.len(), 1);
    assert_eq!(selected[0].queries[0].name, "detail");
    assert!(missing.is_err());
    assert!(blank.is_err());
    assert_eq!(all[0].queries.len(), 2);
}

#[test]
fn should_reject_incorrect_or_incomplete_ordered_answers() {
    // Arrange
    let workload = tiny();
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let query = &workload.queries[0];

    // Act
    let (result, memory) = db.request(&query.sql);
    let correct = query.verify(&result);
    drop(result);
    let wrong = [
        "SELECT id,label FROM items ORDER BY id DESC",
        "SELECT id,label FROM items WHERE id = 1",
        "SELECT id FROM items ORDER BY id",
        "SELECT id,'Sam' FROM items ORDER BY id",
        "SELECT '1',label FROM items ORDER BY id",
    ]
    .map(|sql| query.verify(&db.execute(sql)));

    // Assert
    correct.expect("exact complete answer");
    assert!(memory.peak_bytes() > 0);
    assert!(wrong.iter().all(Result::is_err));
}

#[test]
fn should_require_a_real_result_set_for_an_expected_empty_answer() {
    // Arrange
    let workload = tiny();
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let query = &workload.queries[1];

    // Act
    let empty = query.verify(&db.execute(&query.sql));
    let wrong_width = query.verify(&db.execute("SELECT id,label FROM items WHERE id < 0"));
    let command = query.verify(&db.execute("CREATE TABLE more_items (id INTEGER PRIMARY KEY)"));

    // Assert
    empty.expect("one-column empty row set");
    assert!(wrong_width.is_err());
    assert!(command.is_err());
}

#[test]
fn should_report_only_fresh_work_for_the_scan_after_a_join() {
    // Arrange
    let mut before = RuntimeMetricsSnapshot::default();
    before.joins.executions = 6;
    before.joins.last_strategy = "indexed_join_chain".into();
    before.query.peak_accounted_memory_bytes = 1_000_000;
    before.read_paths.index_seek_scans = 12;
    before.storage.data.reads = 8;
    let mut after = before.clone();
    after.query.count += 1;
    after.plan_cache.hits += 1;
    after.storage.data.reads += 47;
    let memory = RequestMemory::new(1024);
    drop(memory.reserve(128).expect("request peak"));

    // Act
    let scan = work::delta(&before, &after, &memory, 0).expect("scan evidence");
    after.joins.executions += 2;
    after.joins.last_strategy = "merge".into();
    let joined = work::delta(&before, &after, &memory, 0).expect("join evidence");

    // Assert
    assert!(scan["join_strategy"].is_null());
    assert_eq!(scan["joins"]["executions"], 0);
    assert_eq!(scan["read_paths"]["index_seek_scans"], 0);
    assert_eq!(scan["storage_data"]["reads"], 47);
    assert_eq!(scan["plan_cache"]["hits"], 1);
    assert_eq!(scan["query_memory"]["peak_bytes"], 128);
    assert_eq!(joined["joins"]["executions"], 2);
    assert_eq!(joined["join_strategy"], "merge");
}

#[test]
fn should_refuse_cached_or_multi_statement_measurements() {
    // Arrange
    let before = RuntimeMetricsSnapshot::default();
    let mut after = before.clone();
    after.query.count = 1;
    after.execution_result_cache.hits = 1;
    let memory = RequestMemory::new(1024);

    // Act
    let cached = work::delta(&before, &after, &memory, 0);
    after.execution_result_cache.hits = 0;
    after.query.count = 2;
    let combined = work::delta(&before, &after, &memory, 0);

    // Assert
    assert!(cached.is_err());
    assert!(combined.is_err());
}

#[test]
fn should_accept_only_the_expected_text_rows_from_a_wire_client() {
    // Arrange
    let workload = tiny();
    let query = &workload.queries[0];
    let row = |id: &str, label: Option<&str>| vec![Some(id.to_owned()), label.map(str::to_owned)];

    // Act
    let exact = query.verify_text(&[row("1", Some("Sam's")), row("2", None)]);
    let numeric = query.verify_text(&[row("1.00", Some("Sam's")), row("2", None)]);
    let wrong = [
        vec![row("2", None), row("1", Some("Sam's"))],
        vec![row("1", Some("Sam's"))],
        vec![row("1", Some("Sam")), row("2", None)],
        vec![row("1", Some("Sam's")), row("2", Some(""))],
        vec![vec![Some("1".to_owned())], row("2", None)],
    ]
    .map(|rows| query.verify_text(&rows));

    // Assert
    exact.expect("exact text answer");
    numeric.expect("integers compare as numbers");
    assert!(wrong.iter().all(Result::is_err));
}

#[test]
fn should_give_each_database_its_own_wire_secret() {
    // Arrange
    let workload = tiny();

    // Act
    let first = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let second = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let distinct = first.config().password != second.config().password;

    // Assert
    // Compared without printing either secret.
    assert_eq!(first.config().password.len(), 32);
    assert!(distinct, "each database has its own wire secret");
}

#[test]
fn should_name_the_quoted_workload_schema_for_wire_sessions() {
    // Arrange
    let workload = tiny();

    // Act
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);

    // Assert
    assert_eq!(db.schema(), "\"orders_relational\"");
}

#[test]
fn should_report_access_work_that_is_not_a_row_scan() {
    // Arrange
    let before = RuntimeMetricsSnapshot::default();
    let mut after = before.clone();
    after.query.count = 1;
    after.aggregate_acceleration.direct_scans = 1;
    after.aggregate_acceleration.direct_materialized_values = 2_148;
    after.column_batches.segments_read = 3;
    after.parallel_aggregation.groups = 12;
    after.read_paths.storage_top_k_scans = 1;
    let memory = RequestMemory::new(1024);

    // Act
    let observed = work::delta(&before, &after, &memory, 0).expect("aggregate evidence");

    // Assert
    assert_eq!(observed["aggregate_acceleration"]["direct_scans"], 1);
    assert_eq!(
        observed["aggregate_acceleration"]["direct_materialized_values"],
        2_148
    );
    assert_eq!(observed["column_batches"]["segments_read"], 3);
    assert_eq!(observed["parallel_aggregation"]["groups"], 12);
    assert_eq!(observed["read_paths"]["storage_top_k_scans"], 1);
    assert_eq!(observed["time_series"]["scans"], 0);
}

fn stack(frames: &[&str]) -> Vec<String> {
    frames.iter().map(|frame| (*frame).to_owned()).collect()
}

#[test]
fn should_charge_a_storage_read_inside_the_executor_to_storage_while_executing() {
    // Arrange
    let read = stack(&[
        "cntryl_midge::tree::Cursor::next",
        "cassie_engine::executor::scan::HeapScan::next",
        "cassie_engine::app::query_lifecycle::Cassie::execute_sql_converted",
    ]);

    // Act
    let charged = (classify::phase(&read), classify::component(&read));

    // Assert
    assert_eq!(charged, ("execute", "storage"));
}

#[test]
fn should_charge_library_code_to_the_innermost_cassie_caller() {
    // Arrange
    let sort = stack(&[
        "core::slice::sort::stable::driftsort_main",
        "cassie_engine::executor::aggregate::finish_groups",
        "cassie_engine::executor::run",
        "tokio::runtime::task::raw::poll",
    ]);

    // Act
    let charged = (classify::phase(&sort), classify::component(&sort));
    let function = classify::cassie_function(&sort);

    // Assert
    assert_eq!(charged, ("execute", "executor"));
    assert_eq!(
        function,
        Some("cassie_engine::executor::aggregate::finish_groups")
    );
}

#[test]
fn should_read_a_trait_impl_frame_by_its_self_type() {
    // Arrange
    let decode = stack(&[
        "<cassie_storage::row_blob::LaneReader as core::iter::Iterator>::next",
        "cassie_engine::executor::scan::HeapScan::next",
    ]);
    let unmatched = stack(&["core::ptr::drop_in_place", "std::thread::lifecycle"]);

    // Act
    let charged = [
        classify::component(&decode),
        classify::component(&unmatched),
    ];

    // Assert
    assert_eq!(charged, ["row_decode", "other"]);
}

#[test]
fn should_summarize_each_sample_into_every_view() {
    // Arrange
    let stacks = vec![
        (stack(&["malloc", "cassie_engine::planner::plan"]), 3),
        (
            stack(&[
                "__memmove_avx_unaligned_erms",
                "cassie_server::pgwire::encode_row",
            ]),
            2,
        ),
        (stack(&["cassie_engine::executor::filter"]), 5),
    ];

    // Act
    let summary = classify::summarize(&stacks, 2);

    // Assert
    assert_eq!(summary.total, 10);
    assert_eq!(summary.allocation, 3);
    assert_eq!(summary.copy, 2);
    assert_eq!(summary.phases["plan"]["planner"], 3);
    assert_eq!(summary.phases["pgwire_protocol"]["pgwire_protocol"], 2);
    assert_eq!(summary.phases["execute"]["executor"], 5);
    assert_eq!(
        summary.functions[0],
        ("cassie_engine::executor::filter".to_owned(), 5)
    );
    assert_eq!(summary.functions.len(), 2);
    assert_eq!(summary.leaves[0].0, "cassie_engine::executor::filter");
}

#[test]
fn should_drop_only_a_legacy_symbol_hash() {
    // Arrange
    let names = [
        "cassie_engine::executor::run::h0123456789abcdef",
        "cassie_engine::executor::hash_join",
        "cassie_engine::executor::run::hzz",
    ];

    // Act
    let cleaned = names.map(classify::clean);

    // Assert
    assert_eq!(
        cleaned,
        [
            "cassie_engine::executor::run",
            "cassie_engine::executor::hash_join",
            "cassie_engine::executor::run::hzz",
        ]
    );
}

#[test]
fn should_name_an_inlined_frame_by_the_module_of_its_source_file() {
    // Arrange
    let frames = [
        ("execute_bound_query", Some("/w/cassie/crates/cassie-engine/src/app/query_bound.rs")),
        (
            "{closure#0}<u8>",
            Some("/h/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/cntryl-midge-table-0.11.2/src/memtable/skiplist/cursor.rs"),
        ),
        ("fold<u8>", Some("/rustc/0123abcd/library/core/src/iter/traits/iterator.rs")),
        ("read_lanes", Some("/w/cassie/crates/cassie-storage/src/adapter/mod.rs")),
        ("cpu_profile", Some("/w/cassie/crates/cassie-e2e/benches/tier3_application_queries.rs")),
        ("<cassie_sql::Parser>::parse", Some("/w/cassie/crates/cassie-sql/src/parser.rs")),
        ("malloc", None),
    ];

    // Act
    let named = frames.map(|(name, file)| classify::qualify(name, file.map(std::path::Path::new)));

    // Assert
    assert_eq!(
        named,
        [
            "cassie_engine::app::query_bound::execute_bound_query",
            "cntryl_midge_table::memtable::skiplist::cursor::{closure#0}<u8>",
            "core::iter::traits::iterator::fold<u8>",
            "cassie_storage::adapter::read_lanes",
            "tier3_application_queries::cpu_profile",
            "<cassie_sql::Parser>::parse",
            "malloc",
        ]
    );
}

#[test]
fn should_charge_a_name_lookup_made_while_executing_to_execution() {
    // Arrange
    let lookup = stack(&[
        "cassie_sql::column_identifier::lookup_key",
        "cassie_engine::executor::typed_batch::column::cell",
        "cassie_sql::parser::Parser::parse_statement",
    ]);
    let parsing = stack(&[
        "cassie_sql::column_identifier::lookup_key",
        "cassie_sql::parser::expr::parse_column",
        "cassie_engine::app::query_lifecycle::execute_sql_converted",
    ]);

    // Act
    let charged =
        [lookup, parsing].map(|stack| (classify::phase(&stack), classify::component(&stack)));

    // Assert
    assert_eq!(
        charged,
        [("execute", "name_resolution"), ("parse", "name_resolution")]
    );
}

#[test]
fn should_charge_statement_handling_to_the_session_whichever_client_called() {
    // Arrange
    let embedded = stack(&[
        "cassie_core::request::reserve_local_tracker_memory",
        "cassie_engine::app::query_lifecycle::execute_sql_converted",
        "tier3_application_queries::cpu_profile",
    ]);
    let wire = stack(&[
        "cassie_core::request::reserve_local_tracker_memory",
        "cassie_engine::app::query_lifecycle::execute_sql_converted",
        "cassie_server::pgwire::simple_query::run",
        "tokio::runtime::task::raw::poll",
    ]);
    let encode = stack(&[
        "cassie_core::types::typed::render_text",
        "cassie_server::pgwire::rows::encode_data_row",
        "tokio::runtime::task::raw::poll",
    ]);

    // Act
    let phases = [&embedded, &wire, &encode].map(|stack| classify::phase(stack));

    // Assert
    assert_eq!(phases, ["session", "session", "pgwire_protocol"]);
}

#[test]
fn should_charge_engine_helpers_to_the_phase_that_called_them() {
    // Arrange
    let cursor = stack(&[
        "cntryl_midge_table::memtable::skiplist::cursor::next_with",
        "cassie_engine::app::document_scans::session_cursor::try_next_lanes",
        "cassie_engine::executor::typed_batch::scan::next_batch",
        "cassie_engine::app::query_bound::execute_bound_query",
    ]);
    let interrupt = stack(&[
        "cassie_engine::runtime::controls::interruption",
        "cassie_engine::app::document_scans::session_cursor::try_next_lanes",
        "cassie_engine::app::query_bound::execute_bound_query",
    ]);
    let cleanup = stack(&[
        "cassie_engine::app::schema_cleanup::run_deferred_schema_cleanup",
        "cassie_engine::app::query_lifecycle::execute_sql_converted",
    ]);

    // Act
    let charged = [&cursor, &interrupt, &cleanup]
        .map(|stack| (classify::phase(stack), classify::component(stack)));

    // Assert
    assert_eq!(
        charged,
        [
            ("execute", "storage"),
            ("execute", "interrupt_checks"),
            ("session", "schema_cleanup"),
        ]
    );
}

#[test]
fn should_name_a_fallback_reason_only_when_that_fallback_happened() {
    // Arrange
    let mut before = RuntimeMetricsSnapshot::default();
    before.column_batches.last_fallback_reason = "stale from an earlier statement".into();
    let mut after = before.clone();
    after.query.count = 1;
    after.parallel_aggregation.fallback_aggregations = 1;
    after.parallel_aggregation.last_fallback_reason = "below parallel row threshold".into();
    let memory = RequestMemory::new(1024);

    // Act
    let observed = work::delta(&before, &after, &memory, 0).expect("fallback evidence");

    // Assert
    assert_eq!(
        observed["fallback_reasons"],
        json!({"parallel_aggregation": "below parallel row threshold"})
    );
}

#[test]
fn should_attribute_extracted_subsystems_inside_executor_dispatch() {
    // Arrange
    let expected = [
        ("cassie_planner::used", "plan", "planner"),
        ("cassie_binder::BindingContext::new", "bind", "binder"),
        (
            "cassie_catalog::LookupScope::current_schema",
            "execute",
            "name_resolution",
        ),
        ("cassie_runtime::statement::work", "execute", "runtime"),
        (
            "cassie_executor::IntegerLanes::try_for_each_valid",
            "execute",
            "executor",
        ),
        (
            "cassie_expressions::like::controlled",
            "execute",
            "executor",
        ),
        (
            "cassie_ddl::sql_text_tokens::tokenize",
            "execute",
            "executor",
        ),
        (
            "cassie_mutations::apply_identity_policy",
            "execute",
            "executor",
        ),
        (
            "cassie_maintenance::rollup_expression::format_case",
            "execute",
            "executor",
        ),
    ];

    // Act
    let observed = expected.map(|(frame, _, _)| {
        let stack = [
            frame.to_owned(),
            "cassie_engine::executor::execution::dispatch".to_owned(),
        ];
        (frame, classify::phase(&stack), classify::component(&stack))
    });

    // Assert
    assert_eq!(observed, expected);
}

#[path = "../tier3_system_typed_primitive/finished_input_gate.rs"]
mod finished_input_gate;

/// Refs #1875
#[test]
fn should_require_the_finished_input_child_marker_on_a_named_dispatch() {
    // Arrange
    let valid =
        br#"{"inputs":{"tier":"tier3","profile":"full","owner":"tier3_system_typed_primitive"}}"#;
    let wrong_owner =
        br#"{"inputs":{"tier":"tier3","profile":"full","owner":"tier3_system_query"}}"#;
    let cases: [(Option<&str>, &str, &[u8], bool); 5] = [
        (Some("1"), "workflow_dispatch", valid, true),
        (Some("1"), "workflow_dispatch", wrong_owner, false),
        (Some("1"), "schedule", valid, false),
        (None, "workflow_dispatch", valid, false),
        (Some("other"), "workflow_dispatch", valid, false),
    ];

    // Act
    let selected = cases.map(|(marker, event, input, _)| {
        finished_input_gate::is_selected_child(marker, || {
            sales_counter_dispatch::selects(
                event,
                "Bench Tiers 1–3",
                "full",
                Some("tier3_system_typed_primitive"),
                || input,
            )
            .expect("dispatch inputs")
        })
    });

    // Assert
    assert_eq!(selected, cases.map(|(_, _, _, expected)| expected));
}
