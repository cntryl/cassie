//! Rows that a read touches, and what `EXPLAIN ANALYZE` says about it. Work is
//! counted by the runtime counters, never by time.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn counter(fixture: &SqlFixture, group: &str, name: &str) -> u64 {
    fixture.cassie.metrics()[group][name]
        .as_u64()
        .unwrap_or_else(|| panic!("counter {group}.{name}"))
}

/// Rows of `sql`, and how far `sql` moved each of the counters.
fn measured<const N: usize>(
    fixture: &SqlFixture,
    counters: [(&str, &str); N],
    sql: &str,
) -> (Vec<Vec<Value>>, [u64; N]) {
    let before = counters.map(|(group, name)| counter(fixture, group, name));
    let rows = fixture.rows(sql);
    let after = counters.map(|(group, name)| counter(fixture, group, name));
    (
        rows,
        std::array::from_fn(|index| after[index] - before[index]),
    )
}

const SCANNED: (&str, &str) = ("read_paths", "collection_scan_rows");
const NAMED: (&str, &str) = ("read_paths", "index_candidate_rows");
const ORDERED: (&str, &str) = ("read_paths", "ordered_rows");
const SCAN_OPENS: (&str, &str) = ("parallel_scans", "fallback_scans");

fn integers(values: &[i64]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::Int64(*value)])
        .collect()
}

fn text_of(rows: &[Vec<Value>]) -> String {
    rows.iter()
        .flatten()
        .map(|value| match value {
            Value::String(line) => line.clone(),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn outer_and_inner(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE w (id INTEGER PRIMARY KEY)",
            "CREATE TABLE k (id INTEGER PRIMARY KEY, w_id INTEGER, n INTEGER)",
            "INSERT INTO w SELECT x FROM generate_series(1, 20) s(x)",
            "INSERT INTO k SELECT x, x % 20 + 1, x FROM generate_series(1, 200) s(x)",
        ],
    )
}

/// Refs #2006.
#[test]
fn should_read_the_inner_table_of_a_lateral_subquery_once_for_all_outer_rows() {
    // Arrange
    let fixture = outer_and_inner("lateral-read-once");
    let queries = [
        "SELECT w.id, x.n FROM w, LATERAL (SELECT k.n FROM k WHERE k.w_id = w.id \
         ORDER BY k.n LIMIT 1) x WHERE w.id < 4 ORDER BY w.id",
        "SELECT w.id, x.n FROM w LEFT JOIN LATERAL (SELECT k.n FROM k WHERE k.w_id = w.id \
         ORDER BY k.n LIMIT 1) x ON true WHERE w.id < 4 ORDER BY w.id",
    ];

    // Act
    let results = queries.map(|query| measured(&fixture, [SCANNED, NAMED], query));

    // Assert
    let expected = [[1, 20], [2, 1], [3, 2]].map(|row| row.map(Value::Int64).to_vec());
    for (query, (rows, [scanned, named])) in queries.iter().zip(results) {
        assert_eq!(rows, expected, "{query}");
        assert!(scanned + named <= 220, "{scanned} + {named} rows: {query}");
    }
}

/// Refs #2006. `ARRAY` subqueries read their source once; this keeps it so.
#[test]
fn should_read_the_inner_table_of_an_array_subquery_once_for_all_outer_rows() {
    // Arrange
    let fixture = outer_and_inner("array-read-once");

    // Act
    let (rows, [scanned, named]) = measured(
        &fixture,
        [SCANNED, NAMED],
        "SELECT w.id, ARRAY(SELECT k.n FROM k WHERE k.w_id = w.id ORDER BY k.n LIMIT 2) \
         FROM w WHERE w.id < 4 ORDER BY w.id",
    );

    // Assert
    assert_eq!(rows.len(), 3);
    assert!(scanned + named <= 220, "{scanned} + {named} rows");
}

fn filtered_relations(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE a (id INTEGER PRIMARY KEY, active BOOLEAN)",
            "CREATE TABLE b (id INTEGER PRIMARY KEY)",
            "INSERT INTO a SELECT x, true FROM generate_series(1, 1000) s(x)",
            "INSERT INTO b SELECT x FROM generate_series(1, 1000) s(x)",
            "CREATE VIEW active_rows AS SELECT * FROM a WHERE active",
        ],
    )
}

/// Refs #2034.
#[test]
fn should_read_one_row_for_a_key_filter_over_a_view_a_derived_table_as_well_as_a_cte() {
    // Arrange
    let fixture = filtered_relations("pushed-key-filter");
    let queries = [
        "SELECT id FROM active_rows WHERE id = 42",
        "SELECT id FROM (SELECT * FROM a WHERE active) d WHERE id = 43",
        "WITH c AS (SELECT * FROM a WHERE active) SELECT id FROM c WHERE id = 44",
    ];

    // Act
    let results = queries.map(|query| measured(&fixture, [SCANNED, NAMED], query));

    // Assert
    for ((query, key), (rows, [scanned, named])) in queries.iter().zip([42, 43, 44]).zip(results) {
        assert_eq!(rows, integers(&[key]), "{query}");
        assert!(scanned + named <= 1, "{scanned} + {named} rows: {query}");
    }
}

/// Refs #2034.
#[test]
fn should_stop_reading_a_simple_view_once_its_limit_is_reached() {
    // Arrange
    let fixture = filtered_relations("view-limit");

    // Act
    let (rows, [scanned]) = measured(&fixture, [SCANNED], "SELECT id FROM active_rows LIMIT 10");

    // Assert
    assert_eq!(rows.len(), 10);
    assert!(scanned <= 10, "{scanned} rows");
}

/// Refs #2099.
#[test]
fn should_not_read_the_second_side_of_union_all_when_the_first_fills_the_limit() {
    // Arrange
    let fixture = filtered_relations("union-limit");

    // Act
    let (rows, [scanned, openings]) = measured(
        &fixture,
        [SCANNED, ("read_paths", "collection_scans")],
        "SELECT id FROM a UNION ALL SELECT id FROM b LIMIT 10",
    );

    // Assert
    assert_eq!(rows.len(), 10);
    assert_eq!(openings, 1, "tables scanned");
    assert!(scanned < 1000, "{scanned} rows");
}

/// Refs #2099. The results are those of `PostgreSQL`.
#[test]
fn should_keep_the_rows_of_union_all_with_an_order_as_well_as_an_offset() {
    // Arrange
    let fixture = sql_fixture(
        "union-window",
        &[
            "CREATE TABLE l (id INTEGER PRIMARY KEY)",
            "CREATE TABLE r (id INTEGER PRIMARY KEY)",
            "INSERT INTO l VALUES (1), (2), (3)",
            "INSERT INTO r VALUES (1), (2), (3)",
        ],
    );
    let cases: [(&str, &[i64]); 6] = [
        (
            "SELECT id FROM l UNION ALL SELECT id FROM r LIMIT 2 OFFSET 2",
            &[3, 1],
        ),
        (
            "SELECT id AS k FROM l UNION ALL SELECT -id FROM r ORDER BY k LIMIT 2 OFFSET 2",
            &[-1, 1],
        ),
        (
            "SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 LIMIT 1 OFFSET 1",
            &[2],
        ),
        ("SELECT 1 UNION ALL SELECT 1 UNION SELECT 1 LIMIT 5", &[1]),
        (
            "SELECT 1 UNION ALL SELECT 1 / (id - 1) FROM r LIMIT 1",
            &[1],
        ),
        (
            "SELECT id FROM l UNION ALL SELECT 1 / (id - 1) FROM r LIMIT 0",
            &[],
        ),
    ];

    // Act
    let rows = cases.map(|(query, _)| fixture.rows(query));
    let failed = fixture.execute("SELECT 1 UNION ALL SELECT 1 / (id - 1) FROM r LIMIT 2");

    // Assert
    for ((query, expected), rows) in cases.iter().zip(rows) {
        assert_eq!(rows, integers(expected), "{query}");
    }
    assert_eq!(failed.expect_err("division by zero").sql_state(), "22012");
}

/// An index answers the filter. The sort then needs a column that is neither
/// selected nor filtered. Refs #2464.
#[test]
fn should_sort_an_index_read_by_an_expression_over_an_unselected_column() {
    // Arrange
    let fixture = sql_fixture(
        "index-read-sort",
        &[
            "CREATE TABLE d (id INTEGER PRIMARY KEY, k INTEGER, v TEXT, w INTEGER)",
            "INSERT INTO d VALUES (1, 1, 'c', 5), (2, 1, 'a', 9), (3, 1, NULL, 1), (4, 1, 'b', 7), \
             (5, 2, 'z', 0)",
            "CREATE INDEX d_k ON d (k)",
        ],
    );
    let cases: [(&str, &[i64]); 5] = [
        (
            "SELECT id FROM d WHERE k = 1 ORDER BY v || 'x' LIMIT 2",
            &[2, 4],
        ),
        (
            "SELECT id FROM d WHERE k = 1 ORDER BY v || 'x'",
            &[2, 4, 1, 3],
        ),
        (
            "SELECT q.id FROM d q WHERE q.k = 1 ORDER BY -q.w LIMIT 3",
            &[2, 4, 1],
        ),
        (
            "SELECT id AS w FROM d WHERE k = 1 ORDER BY w DESC LIMIT 2",
            &[4, 3],
        ),
        (
            "SELECT w AS q FROM d WHERE k = 1 ORDER BY q LIMIT 2",
            &[1, 5],
        ),
    ];

    // Act
    let rows = cases.map(|(query, _)| fixture.rows(query));

    // Assert
    for ((query, expected), rows) in cases.iter().zip(rows) {
        assert_eq!(rows, integers(expected), "{query}");
    }
}

/// Refs #2039.
#[test]
fn should_join_on_expressions_without_a_nested_loop() {
    // Arrange
    let fixture = sql_fixture(
        "expression-join",
        &[
            "CREATE TABLE a (id INTEGER PRIMARY KEY, email TEXT)",
            "CREATE TABLE b (id INTEGER PRIMARY KEY, email TEXT)",
            "CREATE TABLE days (day DATE)",
            "CREATE TABLE e (id INTEGER PRIMARY KEY, created_at TIMESTAMP)",
            "INSERT INTO a VALUES (1, 'Ann'), (2, 'BOB'), (3, NULL)",
            "INSERT INTO b VALUES (1, 'ann'), (2, 'bob'), (3, NULL), (4, 'ANN')",
            "INSERT INTO days VALUES ('2026-01-01'), ('2026-01-02')",
            "INSERT INTO e VALUES (1, '2026-01-01 10:00'), (2, '2026-01-01 23:00')",
        ],
    );
    let queries = [
        "SELECT a.id, b.id FROM a JOIN b ON lower(a.email) = lower(b.email) ORDER BY 1, 2",
        "SELECT d.day::text, e.id FROM days d LEFT JOIN e ON e.created_at::date = d.day \
         ORDER BY 1, 2",
    ];

    // Act
    let results = queries.map(|query| {
        let rows = fixture.rows(query);
        (
            rows,
            fixture.cassie.metrics()["joins"]["last_strategy"].clone(),
        )
    });

    // Assert
    let text = |value: &str| Value::String(value.to_owned());
    assert_eq!(
        results[0].0,
        [[1, 1], [1, 4], [2, 2]].map(|row| row.map(Value::Int64).to_vec())
    );
    assert_eq!(
        results[1].0,
        [
            vec![text("2026-01-01"), Value::Int64(1)],
            vec![text("2026-01-01"), Value::Int64(2)],
            vec![text("2026-01-02"), Value::Null],
        ]
    );
    for (query, (_, strategy)) in queries.iter().zip(results) {
        assert_ne!(strategy, "nested_loop", "{query}");
    }
}

/// Refs #2042. A scan open is counted once for each time a table is read from
/// its start, so one hash join counts one and key lookups count none.
#[test]
fn should_not_reopen_the_table_for_each_element_of_an_unnested_list() {
    // Arrange
    let fixture = sql_fixture(
        "unnest-join",
        &[
            "CREATE TABLE keyed (id INTEGER PRIMARY KEY)",
            "CREATE TABLE plain (id INTEGER)",
            "INSERT INTO keyed SELECT x FROM generate_series(1, 100) s(x)",
            "INSERT INTO plain SELECT x FROM generate_series(1, 100) s(x)",
        ],
    );
    let queries = ["keyed", "plain"].map(|table| {
        format!(
            "SELECT t.id FROM unnest(ARRAY[4, 7, 9, 11, 13, 15]) k(id) \
             JOIN {table} t ON t.id = k.id ORDER BY t.id"
        )
    });

    // Act
    let results = queries
        .each_ref()
        .map(|query| measured(&fixture, [SCAN_OPENS], query));

    // Assert
    for (query, (rows, [opens])) in queries.iter().zip(results) {
        assert_eq!(rows, integers(&[4, 7, 9, 11, 13, 15]), "{query}");
        assert!(opens <= 1, "{opens} table openings: {query}");
    }
}

/// Refs #2057. Regions times products is 10,000 rows; each connected join keeps
/// the 2,000 orders.
#[test]
fn should_join_orders_before_it_combines_unconnected_small_tables() {
    // Arrange
    let fixture = sql_fixture(
        "stale-statistics-order",
        &[
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, region_id INTEGER, product_id INTEGER)",
            "CREATE TABLE products (id INTEGER PRIMARY KEY)",
            "CREATE TABLE regions (id INTEGER PRIMARY KEY)",
            "INSERT INTO regions SELECT x FROM generate_series(1, 50) s(x)",
            "INSERT INTO products SELECT x FROM generate_series(1, 200) s(x)",
            "INSERT INTO orders SELECT x, x % 50 + 1, x % 200 + 1 FROM generate_series(1, 2000) s(x)",
        ],
    );

    // Act
    let (rows, [matched]) = measured(
        &fixture,
        [("joins", "matched_rows_total")],
        "SELECT count(*) FROM orders \
         JOIN regions ON regions.id = orders.region_id \
         JOIN products ON products.id = orders.product_id",
    );

    // Assert
    assert_eq!(rows, integers(&[2000]));
    assert!(matched <= 4000, "{matched} matched rows");
}

fn orders(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE o (id INTEGER PRIMARY KEY, tenant_id INTEGER NOT NULL, status TEXT NOT NULL)",
            "INSERT INTO o SELECT x, 99, 'open' FROM generate_series(1, 1000) s(x)",
        ],
    )
}

/// Refs #1859.
#[test]
fn should_report_a_bounded_read_for_a_primary_key_lookup_with_further_conditions() {
    // Arrange
    let fixture = orders("key-lookup-explain");

    // Act
    let plan = text_of(&fixture.rows(
        "EXPLAIN ANALYZE SELECT id FROM o WHERE tenant_id = 99 AND id = 470 AND status = 'open'",
    ));
    let (rows, [scanned, named]) = measured(
        &fixture,
        [SCANNED, NAMED],
        "SELECT id FROM o WHERE tenant_id = 99 AND id = 471 AND status = 'open'",
    );

    // Assert
    assert_eq!(rows, integers(&[471]));
    assert!(scanned + named <= 1, "{scanned} + {named} rows");
    assert!(!plan.contains("access_path=collection_scan"), "{plan}");
    assert!(!plan.contains("index-bounds-unavailable"), "{plan}");
}

/// Refs #1869.
#[test]
fn should_name_the_access_path_that_ran_in_explain_analyze() {
    // Arrange
    let fixture = sql_fixture(
        "observed-access-path",
        &[
            "CREATE TABLE ix (id INTEGER PRIMARY KEY, owner INTEGER, note TEXT)",
            "INSERT INTO ix SELECT x, x % 100, 'n' FROM generate_series(1, 2000) s(x)",
            "CREATE INDEX ix_owner ON ix(owner)",
        ],
    );

    // Act
    let plan = text_of(
        &fixture.rows("EXPLAIN ANALYZE SELECT id FROM ix WHERE owner = 14 AND note <> 'x'"),
    );

    // Assert
    assert!(plan.contains("index_candidate_rows=20"), "{plan}");
    assert!(!plan.contains("access_path=collection_scan"), "{plan}");
    assert!(!plan.contains("index-bounds-unavailable"), "{plan}");
}

/// Refs #1869.
#[test]
fn should_keep_the_scan_path_when_the_statement_also_reads_the_whole_table() {
    // Arrange
    let fixture = orders("mixed-access-path");

    // Act
    let plan = text_of(&fixture.rows(
        "EXPLAIN ANALYZE SELECT id FROM o WHERE id + 0 > 990 AND tenant_id = 99 AND \
         status = (SELECT status FROM o WHERE id = 470 AND tenant_id = 99)",
    ));

    // Assert
    assert!(!plan.contains("access_path=index_candidates"), "{plan}");
}

/// Refs #1859.
#[test]
fn should_read_at_most_one_row_for_a_key_that_no_other_condition_matches() {
    // Arrange
    let fixture = orders("key-lookup-misses");

    // Act
    let results = [
        "tenant_id = 99 AND id = 4700 AND status = 'open'",
        "tenant_id = 7 AND id = 470 AND status = 'open'",
        "status = 'closed' AND id = 470 AND tenant_id = 99",
        "id = 470 AND id = 471 AND tenant_id = 99",
        "id = NULL AND tenant_id = 99",
    ]
    .map(|filter| {
        let sql = format!("SELECT id FROM o WHERE {filter}");
        measured(&fixture, [SCANNED, NAMED], &sql)
    });

    // Assert
    for (rows, [scanned, named]) in results {
        assert_eq!(rows, integers(&[]));
        assert!(scanned + named <= 1, "{scanned} + {named} rows");
    }
}

/// Refs #1859.
#[test]
fn should_keep_a_retried_primary_key_lookup_bounded_after_insertion() {
    // Arrange
    let fixture = orders("key-lookup-after-insert");
    let query = "SELECT id FROM o WHERE status = 'open' AND id = 1700 AND tenant_id = 99";

    // Act
    let missing = measured(&fixture, [SCANNED, NAMED], query);
    fixture
        .execute("INSERT INTO o VALUES (1700, 99, 'open')")
        .expect("publish formerly missing key");
    let inserted = measured(&fixture, [SCANNED, NAMED], query);

    // Assert
    assert_eq!(missing, (Vec::new(), [0, 0]));
    assert_eq!(inserted, (integers(&[1700]), [0, 1]));
}

/// Refs #1869.
#[test]
fn should_not_read_rows_for_a_plain_explain() {
    // Arrange
    let fixture = orders("plain-explain");

    // Act
    let (_, read) = measured(
        &fixture,
        [SCANNED, NAMED, ORDERED, SCAN_OPENS],
        "EXPLAIN SELECT sum(id) FROM o WHERE tenant_id = 99",
    );

    // Assert
    assert_eq!(read, [0; 4]);
}

fn observed_fixture(setup: &[&str]) -> SqlFixture {
    let mut config = cassie::config::CassieRuntimeConfig::from_env().expect("runtime config");
    crate::support_sql::test_root_password().clone_into(&mut config.password);
    config.limits.parallel_scan_workers = 1;
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    crate::support_sql_fixture::sql_fixture_with_config("observed-source-reads", setup, config)
}

fn observed_reads() -> SqlFixture {
    observed_fixture(&[
        "CREATE TABLE observed (id INTEGER PRIMARY KEY, n INTEGER)",
        "INSERT INTO observed VALUES (1, 4), (2, 4), (3, 9)",
        "CREATE TABLE observed_empty (id INTEGER PRIMARY KEY, n INTEGER)",
    ])
}

fn observed_named_reads() -> SqlFixture {
    // Mirrors the established named access witness for a nonunique index with a residual.
    observed_fixture(&[
        "CREATE TABLE ix (id INTEGER PRIMARY KEY, owner INTEGER, note TEXT)",
        concat!(
            "INSERT INTO ix SELECT x, x % 100, CASE WHEN x = 14 THEN 'x' ELSE 'n' END ",
            "FROM generate_series(1, 2000) AS s(x)",
        ),
        "CREATE INDEX ix_owner ON ix(owner)",
    ])
}

fn named_answers() -> Vec<Vec<Value>> {
    integers(&(1..20).map(|offset| offset * 100 + 14).collect::<Vec<_>>())
}

fn structured_explain(fixture: &SqlFixture, sql: &str) -> serde_json::Value {
    fixture
        .cassie
        .explain_sql_with_cancellation_converted(
            &fixture.session,
            sql,
            Vec::new(),
            &cassie_runtime::controls::QueryCancellationHandle::new(),
            |output, _| Ok(serde_json::to_value(output.plan()).expect("serialized plan")),
        )
        .expect("explain succeeds")
}

fn assert_source_read(plan: &serde_json::Value, path: &str, rows: usize) {
    assert_eq!(
        plan["analyze"]["source_read"],
        serde_json::json!({"path": path, "rows": rows, "storage_mode": "row"}),
        "{plan}"
    );
}

/// Refs #1869.
#[test]
fn should_distinguish_an_unobserved_source_from_an_empty_heap_read() {
    // Arrange
    let fixture = observed_reads();

    // Act
    let scan = structured_explain(&fixture, "EXPLAIN ANALYZE SELECT n FROM observed");
    let empty = structured_explain(&fixture, "EXPLAIN ANALYZE SELECT n FROM observed_empty");
    let no_source = structured_explain(&fixture, "EXPLAIN ANALYZE SELECT 42");
    let planned = structured_explain(&fixture, "EXPLAIN SELECT n FROM observed");

    // Assert
    assert_source_read(&scan, "collection_scan", 3);
    assert_source_read(&empty, "collection_scan", 0);
    assert!(no_source["analyze"]["source_read"].is_null(), "{no_source}");
    assert!(planned["analyze"].is_null(), "{planned}");
    assert_eq!(scan["analyze"]["actual_rows"], 3);
    assert_eq!(empty["analyze"]["actual_rows"], 0);
}

/// Refs #1869.
#[test]
fn should_count_fetched_index_rows_before_the_remaining_filter() {
    // Arrange
    let fixture = observed_named_reads();
    let query = "SELECT id FROM ix WHERE owner = 14 AND note <> 'x'";

    // Act
    let plan = structured_explain(&fixture, &format!("EXPLAIN ANALYZE {query}"));
    let text = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {query}")));
    let rows = fixture.rows(query);

    // Assert
    assert_source_read(&plan, "index_candidates", 20);
    assert!(
        text.contains("observed_source_path=index_candidates"),
        "{text}"
    );
    assert!(text.contains("observed_source_rows=20"), "{text}");
    let expected = named_answers();
    assert_eq!(rows.len(), expected.len());
    assert!(expected.iter().all(|row| rows.contains(row)), "{rows:?}");
    assert_eq!(plan["analyze"]["actual_rows"], 19);
}

/// Refs #1869.
#[test]
fn should_report_mixed_paths_when_a_second_input_reads_the_heap() {
    // Arrange
    let fixture = observed_named_reads();
    let query = concat!(
        "SELECT id FROM ix WHERE owner = 14 AND note <> 'x' UNION ALL ",
        "SELECT id FROM ix WHERE id + 1 = 2001",
    );

    // Act
    let plan = structured_explain(&fixture, &format!("EXPLAIN ANALYZE {query}"));
    let rows = fixture.rows(query);

    // Assert
    assert_source_read(&plan, "mixed", 2020);
    let mut expected = named_answers();
    expected.push(vec![Value::Int64(2000)]);
    assert_eq!(rows.len(), expected.len());
    assert!(expected.iter().all(|row| rows.contains(row)), "{rows:?}");
}

/// Refs #1869.
#[test]
fn should_attribute_typed_rows_given_a_filter_an_empty_table_and_a_decline() {
    // Arrange
    let fixture = observed_reads();
    let query = "SELECT SUM(n), COUNT(*) FROM observed WHERE n > 4";

    // Act
    let plan = structured_explain(&fixture, &format!("EXPLAIN ANALYZE {query}"));
    let text = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {query}")));
    let empty = structured_explain(
        &fixture,
        "EXPLAIN ANALYZE SELECT SUM(n), COUNT(*) FROM observed_empty",
    );
    let declined = structured_explain(
        &fixture,
        "EXPLAIN ANALYZE SELECT SUM(n + 1), COUNT(*) FROM observed",
    );
    let plain = structured_explain(&fixture, &format!("EXPLAIN {query}"));

    // Assert
    assert_eq!(fixture.rows(query), [vec![Value::Int64(9), Value::Int64(1)]]);
    let work = &plan["analyze"]["typed_work"];
    assert_eq!(work["batches"], 1);
    assert_eq!(work["input_rows"], 3);
    assert_eq!(work["selected_rows"], 1);
    assert_eq!(work["output_rows"], 1);
    assert_eq!(work["heap_lane_batches"], 1);
    assert_eq!(work["document_batches"], 0);
    assert!(text.contains("typed_input_rows=3 typed_selected_rows=1 typed_output_rows=1"));
    assert_eq!(empty["analyze"]["typed_work"]["batches"], 0);
    assert_eq!(empty["analyze"]["typed_work"]["output_rows"], 1);
    assert!(declined["analyze"].get("typed_work").is_none());
    assert_eq!(declined["analyze"]["typed_decline_reason"], "unsupported_projection");
    assert!(plain["analyze"].is_null());
}

/// Refs #1869.
#[test]
fn should_distinguish_completed_typed_aggregates_from_declined_ones() {
    // Arrange
    let fixture = observed_reads();
    let queries = [
        ("SELECT SUM(n), COUNT(*) FROM observed", 3, false),
        ("SELECT SUM(n), COUNT(*) FROM observed_empty", 0, false),
        ("SELECT SUM(DISTINCT n), COUNT(*) FROM observed", 3, true),
        ("SELECT SUM(n + 1), COUNT(*) FROM observed", 3, true),
    ];

    // Act
    let results = queries.map(|(sql, rows, declined)| {
        let plan = structured_explain(&fixture, &format!("EXPLAIN ANALYZE {sql}"));
        (plan, fixture.rows(sql), rows, declined)
    });

    // Assert
    let answers = [
        vec![vec![Value::Int64(17), Value::Int64(3)]],
        vec![vec![Value::Null, Value::Int64(0)]],
        vec![vec![Value::Int64(13), Value::Int64(3)]],
        vec![vec![Value::Int64(20), Value::Int64(3)]],
    ];
    for ((plan, actual, rows, declined), expected) in results.into_iter().zip(answers) {
        assert_source_read(&plan, "collection_scan", rows);
        let typed = &plan["analyze"]["typed_aggregate"];
        assert_eq!(typed["attempts"], 1, "{plan}");
        assert_eq!(typed["declines"], u64::from(declined), "{plan}");
        assert_eq!(typed["completions"], u64::from(!declined), "{plan}");
        assert_eq!(actual, expected);
    }
}

/// Refs #1869.
#[test]
fn should_report_grouped_selection_given_single_table_queries_when_analyzing_execution() {
    // Arrange
    let fixture = observed_reads();
    let queries = [
        (
            "SELECT n, COUNT(*) FROM observed WHERE n > 4 GROUP BY n",
            3,
            false,
        ),
        (
            "SELECT n, COUNT(*) FROM observed_empty GROUP BY n",
            0,
            false,
        ),
        (
            "SELECT n, SUM(DISTINCT id) FROM observed GROUP BY n",
            3,
            true,
        ),
    ];
    let ordinary = "SELECT n, COUNT(*) FROM observed GROUP BY n ORDER BY n LIMIT 1";

    // Act
    let results = queries.map(|(sql, rows, declined)| {
        let plan = structured_explain(&fixture, &format!("EXPLAIN ANALYZE {sql}"));
        let mut answer = fixture.rows(sql);
        answer.sort_by_key(|row| match row[0] {
            Value::Int64(n) => n,
            _ => panic!("integer key"),
        });
        (plan, answer, rows, declined)
    });
    let plain = structured_explain(&fixture, &format!("EXPLAIN {}", queries[0].0));
    let fallback = structured_explain(&fixture, &format!("EXPLAIN ANALYZE {ordinary}"));
    let ordinary_rows = fixture.rows(ordinary);
    let text = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {}", queries[0].0)));

    // Assert
    let answers = [
        vec![vec![Value::Int64(9), Value::Int64(1)]],
        vec![],
        vec![
            vec![Value::Int64(4), Value::Int64(3)],
            vec![Value::Int64(9), Value::Int64(3)],
        ],
    ];
    for ((plan, actual, rows, declined), expected) in results.into_iter().zip(answers) {
        assert_source_read(&plan, "collection_scan", rows);
        let analyze = &plan["analyze"];
        assert_eq!(
            analyze["typed_grouped_aggregate"],
            serde_json::json!({
                "attempts": 1, "declines": u64::from(declined), "completions": u64::from(!declined)
            })
        );
        assert_eq!(analyze["typed_aggregate"]["attempts"], 0);
        assert!(analyze.get("grouped_star").is_none());
        if declined {
            assert!(analyze.get("typed_work").is_none());
            assert_eq!(analyze["typed_decline_reason"], "unsupported_distinct");
        } else {
            assert_eq!(analyze["typed_work"]["input_rows"], rows);
            assert_eq!(analyze["typed_work"]["selected_rows"], expected.len());
            assert_eq!(analyze["typed_work"]["output_rows"], expected.len());
        }
        assert_eq!(actual, expected);
    }
    assert!(plain.get("analyze").is_none_or(serde_json::Value::is_null));
    assert!(fallback["analyze"].get("typed_grouped_aggregate").is_none());
    assert_eq!(ordinary_rows, [vec![Value::Int64(4), Value::Int64(2)]]);
    assert!(text.contains("typed_grouped_aggregate_attempts=1 typed_grouped_aggregate_declines=0 typed_grouped_aggregate_completions=1"));
}

/// Tenant 99 has 500 open orders in each of four seconds.
fn ordered_orders(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE d (id INTEGER PRIMARY KEY, tenant_id INTEGER NOT NULL, status TEXT NOT NULL, \
             created_at TIMESTAMP NOT NULL)",
            "INSERT INTO d SELECT 100000 + x, 99, 'open', \
             TIMESTAMP '2026-01-01 00:02:00' + ((x / 500) * INTERVAL '1 second') \
             FROM generate_series(0, 1999) s(x)",
            "INSERT INTO d SELECT 200000 + x, x % 7, 'open', TIMESTAMP '2026-01-01 00:00:00' \
             FROM generate_series(1, 1000) s(x)",
            "CREATE INDEX d_feed ON d(tenant_id, created_at DESC, id DESC) WHERE status = 'open'",
        ],
    )
}

const DEEP_PAGE: &str = "SELECT id FROM d WHERE tenant_id = 99 AND status = 'open' \
     AND (created_at < TIMESTAMP '2026-01-01 00:02:02' \
     OR (created_at = TIMESTAMP '2026-01-01 00:02:02' AND id < 101015)) \
     ORDER BY created_at DESC, id DESC LIMIT 25";

/// Refs #1860. The page crosses a timestamp boundary after 15 rows.
#[test]
fn should_read_in_proportion_to_the_page_for_a_deep_cursor_over_tied_timestamps() {
    // Arrange
    let fixture = ordered_orders("deep-cursor-work");

    let row_cursor = "SELECT id FROM d WHERE tenant_id = 99 AND status = 'open' \
         AND (created_at, id) < (TIMESTAMP '2026-01-01 00:02:02', 101015) \
         ORDER BY created_at DESC, id DESC LIMIT 25";

    // Act
    let (rows, [scanned, named, ordered]) =
        measured(&fixture, [SCANNED, NAMED, ORDERED], DEEP_PAGE);

    let row_page = fixture.rows(row_cursor);

    // Assert
    let expected = (100_990..101_015).rev().collect::<Vec<_>>();
    assert_eq!(rows, integers(&expected));
    assert_eq!(row_page, rows);
    assert!(
        scanned + named + ordered <= 200,
        "{scanned} scanned, {named} named, {ordered} ordered"
    );
}

/// Refs #1860.
#[test]
fn should_report_the_ordered_access_path_of_a_deep_cursor() {
    // Arrange
    let fixture = ordered_orders("deep-cursor-explain");

    // Act
    let plan = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {DEEP_PAGE}")));

    // Assert
    assert!(!plan.contains("access_path=collection_scan"), "{plan}");
}

#[path = "scan_work/checkpoint_join.rs"]
mod checkpoint_join;

/// A table of 600 rows whose column `v` has the given type and values.
fn typed_table(fixture: &SqlFixture, name: &str, data_type: &str, value: &str) {
    for sql in [
        format!("CREATE TABLE {name} (grp INTEGER, v {data_type}, other INTEGER)"),
        format!("INSERT INTO {name} SELECT x % 3, {value}, x FROM generate_series(1, 600) s(x)"),
    ] {
        fixture.execute(&sql).expect("typed table");
    }
}

/// How many decoded columns five scans of `name` leave in the lane cache, which
/// only holds values that were decoded into typed lanes.
fn lane_fills(fixture: &SqlFixture, name: &str) -> u64 {
    let fills = || {
        fixture.cassie.metrics()["storage"]["lane_cache"]["fills"]
            .as_u64()
            .expect("lane cache fills")
    };
    let before = fills();
    for bound in 0..5 {
        let rows = fixture.rows(&format!(
            "SELECT grp, count(v) FROM {name} WHERE grp >= -{bound} GROUP BY grp ORDER BY grp"
        ));
        assert_eq!(
            rows,
            [0, 1, 2].map(|group| vec![Value::Int64(group), Value::Int64(200)]),
            "{name}"
        );
    }
    fills() - before
}

/// Refs #1870.
#[test]
fn should_decode_each_scalar_column_type_into_typed_lanes() {
    // Arrange
    let fixture = sql_fixture("typed-lane-types", &[]);
    let types = [
        ("INTEGER", "x"),
        ("DOUBLE PRECISION", "x"),
        ("REAL", "x"),
        ("NUMERIC(12,2)", "x"),
        ("VARCHAR(10)", "'v' || x"),
        ("CHAR(6)", "'v' || x"),
        (
            "UUID",
            "('00000000-0000-0000-0000-' || lpad(x::text, 12, '0'))::uuid",
        ),
        ("TIME", "TIME '00:00' + x * INTERVAL '1 second'"),
        (
            "TIMESTAMP",
            "TIMESTAMP '2026-01-01' + x * INTERVAL '1 second'",
        ),
        (
            "TIMESTAMPTZ",
            "TIMESTAMPTZ '2026-01-01 00:00+00' + x * INTERVAL '1 second'",
        ),
    ];
    let names = (0..types.len())
        .map(|index| format!("typed_{index}"))
        .collect::<Vec<_>>();
    for (name, (data_type, value)) in names.iter().zip(types) {
        typed_table(&fixture, name, data_type, value);
    }

    // Act
    let fills = names
        .iter()
        .map(|name| lane_fills(&fixture, name))
        .collect::<Vec<_>>();

    // Assert
    let declined = types
        .iter()
        .zip(fills)
        .filter(|(_, fills)| *fills == 0)
        .map(|((data_type, _), _)| *data_type)
        .collect::<Vec<_>>();
    assert!(declined.is_empty(), "read as documents: {declined:?}");
}

/// Refs #1870.
#[test]
fn should_keep_typed_lanes_after_schema_changes_as_well_as_for_omitted_columns() {
    // Arrange
    let fixture = sql_fixture("typed-lane-history", &[]);
    let histories = [
        (
            "dropped_column",
            "ALTER TABLE dropped_column DROP COLUMN other",
        ),
        (
            "renamed_column",
            "ALTER TABLE renamed_column RENAME COLUMN other TO renamed",
        ),
        (
            "added_column",
            "ALTER TABLE added_column ADD COLUMN later INTEGER",
        ),
    ];
    for (name, change) in histories {
        typed_table(&fixture, name, "INTEGER", "x");
        fixture.execute(change).expect("schema change");
    }
    for sql in [
        "CREATE TABLE omitted_column (grp INTEGER, v INTEGER, other INTEGER)",
        "INSERT INTO omitted_column (grp, v) SELECT x % 3, x FROM generate_series(1, 600) s(x)",
    ] {
        fixture.execute(sql).expect("sparse rows");
    }
    let names = [
        "dropped_column",
        "renamed_column",
        "added_column",
        "omitted_column",
    ];

    // Act
    let fills = names.map(|name| lane_fills(&fixture, name));

    // Assert
    let declined = names
        .iter()
        .zip(fills)
        .filter(|(_, fills)| *fills == 0)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>();
    assert!(declined.is_empty(), "read as documents: {declined:?}");
}

/// Refs #1869.
#[test]
fn should_label_legacy_operator_values_by_their_measurement_scope() {
    // Arrange
    let fixture = sql_fixture(
        "operator-work-scope",
        &[
            "CREATE TABLE o (id INT PRIMARY KEY)",
            "INSERT INTO o VALUES (1), (2)",
        ],
    );
    let query = "SELECT count(*) FROM o WHERE id > 0";

    // Act
    let plain = text_of(&fixture.rows(&format!("EXPLAIN {query}")));
    let analyzed = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {query}")));
    let rows = fixture.rows(query);

    // Assert
    assert_eq!(rows, integers(&[2]));
    assert!(!plain.contains("operator_actual_counts_scope="), "{plain}");
    for marker in [
        "operator_actuals=",
        "operator_actual_counts_scope=plan_estimate_and_statement",
        "operator_elapsed_scope=statement",
        "runtime_diagnostics_scope=runtime_window",
    ] {
        assert!(analyzed.contains(marker), "{marker}: {analyzed}");
    }
    assert!(!analyzed.contains("observed_operator_work="), "{analyzed}");
}

/// Refs #1869.
#[test]
fn should_attest_operator_work_only_after_an_ordered_join_runs() {
    // Arrange
    let fixture = sql_fixture(
        "observed-ordered-join-work",
        &[
            "CREATE TABLE orders (id INT PRIMARY KEY, tenant INT NOT NULL, status TEXT NOT NULL, created INT NOT NULL, account_id INT, product_id INT, payload TEXT)",
            "CREATE TABLE accounts (id INT PRIMARY KEY, name TEXT)",
            "CREATE TABLE products (id INT PRIMARY KEY, price INT)",
            "INSERT INTO orders VALUES (1,7,'open',1,1,1,'first'),(2,7,'open',1,1,1,'second'),(3,7,'open',2,1,2,'rejected'),(4,7,'open',2,2,1,'missing'),(5,7,'closed',3,1,1,'closed')",
            "INSERT INTO accounts VALUES (1,'account')",
            "INSERT INTO products VALUES (1,10),(2,20)",
            "CREATE INDEX order_feed ON orders(tenant, created DESC, id DESC) INCLUDE (account_id,product_id,payload) WHERE status='open'",
        ],
    );
    let query = "SELECT orders.id,orders.payload,accounts.name,products.price FROM orders \
                 JOIN accounts ON orders.account_id=accounts.id \
                 JOIN products ON orders.product_id=products.id \
                 WHERE orders.tenant=7 AND orders.status='open' AND products.price<>20 \
                 ORDER BY orders.created DESC,orders.id DESC LIMIT 2";

    // Act
    let analyzed = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {query}")));
    let rows = fixture.rows(query);
    fixture
        .execute("DROP INDEX order_feed")
        .expect("remove ordered path");
    let fallback = text_of(&fixture.rows(&format!("EXPLAIN ANALYZE {query}")));
    let fallback_rows = fixture.rows(query);

    // Assert
    assert_eq!(rows, fallback_rows);
    assert_eq!(rows.len(), 2);
    assert!(
        analyzed.contains("observed_operator_work=ordered_index_nested_loop:order_index_entries:4,order_rows:4,dimension_probes:7,dimension_base_fetches:6,intermediate_rows:6,fully_joined_rows:3,joined_rows:2"),
        "{analyzed}"
    );
    assert!(!fallback.contains("observed_operator_work="), "{fallback}");
}

/// Refs #1869.
#[test]
fn should_report_staged_aggregate_work_only_for_the_current_request() {
    // Arrange
    let fixture = observed_reads();
    let sql = "SELECT SUM(n), COUNT(*) FROM observed";
    let explain = format!("EXPLAIN ANALYZE {sql}");
    fixture.execute("BEGIN").unwrap();
    fixture
        .execute("INSERT INTO observed VALUES (4, 14)")
        .unwrap();

    // Act
    let staged = structured_explain(&fixture, &explain);
    let staged_rows = fixture.rows(sql);
    fixture.execute("ROLLBACK").unwrap();
    let current = structured_explain(&fixture, &explain);
    let current_rows = fixture.rows(sql);

    // Assert
    assert_eq!(staged_rows, [vec![Value::Int64(31), Value::Int64(4)]]);
    assert_eq!(current_rows, [vec![Value::Int64(17), Value::Int64(3)]]);
    assert_source_read(&staged, "collection_scan", 4);
    assert_source_read(&current, "collection_scan", 3);
    for plan in [staged, current] {
        let typed = &plan["analyze"]["typed_aggregate"];
        assert_eq!(typed["attempts"], 1, "{plan}");
        assert_eq!(typed["completions"], 1, "{plan}");
        assert_eq!(typed["declines"], 0, "{plan}");
    }
}
