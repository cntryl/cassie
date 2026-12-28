//! Ordered pages using a partial index with a tenant prefix and a tied key.

use super::support_read_equivalence::{sql, with_fixture, with_fixture_config};
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

const FEED: &str = "SELECT id FROM orders WHERE tenant = 99 AND status = 'open'";
const ORDER: &str = "ORDER BY created_at DESC, id DESC LIMIT 25";

fn seed(cassie: &Cassie, session: &CassieSession) {
    sql(
        cassie,
        session,
        "CREATE TABLE orders (id INT PRIMARY KEY, tenant INT NOT NULL, status TEXT NOT NULL, \
         created_at TIMESTAMP NOT NULL, tick INT NOT NULL, payload TEXT NOT NULL)",
    );
    // The newest second alone exceeds the initial ordered walk's patience.
    let rows = (1..=132)
        .map(|id| {
            let tick = if id <= 30 {
                1
            } else if id <= 60 {
                2
            } else {
                3
            };
            format!("({id},99,'open',TIMESTAMP '2026-01-01 00:00:0{tick}',{tick},'row')")
        })
        .collect::<Vec<_>>();
    sql(
        cassie,
        session,
        &format!("INSERT INTO orders VALUES {}", rows.join(",")),
    );
    sql(
        cassie,
        session,
        "INSERT INTO orders VALUES \
        (133,99,'closed',TIMESTAMP '2026-01-01 00:00:02',2,'row'), \
        (134,98,'open',TIMESTAMP '2026-01-01 00:00:02',2,'row')",
    );
}

fn index(cassie: &Cassie, session: &CassieSession, key: &str) {
    sql(
        cassie,
        session,
        &format!(
            "CREATE INDEX feed ON orders (tenant, {key} DESC, id DESC) \
         WHERE status = 'open'"
        ),
    );
}

fn ids(cassie: &Cassie, session: &CassieSession, query: &str) -> Vec<i64> {
    sql(cassie, session, query)
        .rows()
        .iter()
        .map(|row| {
            let Value::Int64(id) = row[0] else {
                panic!("expected order id")
            };
            id
        })
        .collect()
}

fn analyze(cassie: &Cassie, session: &CassieSession, query: &str) -> String {
    let result = sql(cassie, session, &format!("EXPLAIN ANALYZE {query}"));
    let Value::String(plan) = &result.rows()[0][0] else {
        panic!("expected text plan")
    };
    plan.clone()
}

fn entries(plan: &str) -> usize {
    plan.split_whitespace()
        .find_map(|part| part.strip_prefix("order_index_entries="))
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("missing entry count in {plan}"))
}

#[test]
fn should_seek_the_inclusive_timestamp_bound_with_an_id_tie_breaker() {
    // Arrange
    with_fixture("ordered_cursor", |cassie, session| {
        seed(cassie, session);
        let cursor = |id| {
            format!(
                "{FEED} AND (created_at < TIMESTAMP '2026-01-01 00:00:02' \
            OR (created_at = TIMESTAMP '2026-01-01 00:00:02' AND id < {id})) {ORDER}"
            )
        };
        let first = format!("{FEED} {ORDER}");
        let deep = cursor(35);
        let next = format!(
            "{FEED} AND (created_at < TIMESTAMP '2026-01-01 00:00:01' \
            OR (created_at = TIMESTAMP '2026-01-01 00:00:01' AND id < 10)) {ORDER}"
        );
        index(cassie, session, "created_at");

        // Act
        let recent = ids(cassie, session, &first);
        let mut tail = ids(cassie, session, &deep);
        tail.extend(ids(cassie, session, &next));
        let plan = analyze(cassie, session, &deep);

        // Assert
        assert_eq!(recent, (108..=132).rev().collect::<Vec<_>>());
        assert_eq!(tail, (1..35).rev().collect::<Vec<_>>());
        assert!(
            plan.contains("actual_access_path=ordered_bounded_scan"),
            "{plan}"
        );
        assert!(plan.contains("actual_fallback_reason=none"), "{plan}");
        assert!(entries(&plan) <= 32, "{plan}");
    });
}

#[test]
fn should_seek_past_a_deep_tie_with_reversed_parameter_comparisons() {
    // Arrange
    with_fixture("tied_parameter", |cassie, session| {
        seed(cassie, session);
        index(cassie, session, "created_at");
        let query =
            format!("{FEED} AND (($2 > id AND $1 = created_at) OR $1 > created_at) {ORDER}");
        let params = vec![
            Value::String("2026-01-01 00:00:03".into()),
            Value::Int64(65),
        ];

        // Act
        let result = cassie
            .execute_sql(session, &query, params.clone())
            .expect("bound page");
        let explain = cassie
            .execute_sql(session, &format!("EXPLAIN ANALYZE {query}"), params)
            .expect("bound plan");

        // Assert
        assert_eq!(
            result.rows(),
            (40..65)
                .rev()
                .map(|id| vec![Value::Int64(id)])
                .collect::<Vec<_>>()
        );
        let Value::String(plan) = &explain.rows()[0][0] else {
            panic!("expected text plan")
        };
        assert!(
            plan.contains("actual_access_path=ordered_bounded_scan"),
            "{plan}"
        );
        assert!(entries(plan) <= 32, "{plan}");
    });
}

#[test]
fn should_keep_a_pinned_page_when_another_session_writes_at_the_cursor() {
    // Arrange
    with_fixture("cursor_snapshot", |cassie, session| {
        seed(cassie, session);
        index(cassie, session, "created_at");
        let writer = cassie.create_session("writer", None);
        let query = format!(
            "{FEED} AND (created_at < TIMESTAMP '2026-01-01 00:00:02' \
             OR (created_at = TIMESTAMP '2026-01-01 00:00:02' AND id < 35)) {ORDER}"
        );
        sql(cassie, session, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        let expected = ids(cassie, session, &query);

        // Act
        sql(
            cassie,
            &writer,
            "UPDATE orders SET status = 'closed' WHERE id = 34",
        );
        let pinned = ids(cassie, session, &query);
        sql(cassie, session, "COMMIT");
        let current = ids(cassie, session, &query);

        // Assert
        assert_eq!(pinned, expected);
        assert_eq!(current, (9..34).rev().collect::<Vec<_>>());
    });
}

#[test]
fn should_apply_only_valid_cursor_bounds_to_extended_timestamps() {
    // Arrange
    with_fixture("timestamp_order", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE orders (id INT PRIMARY KEY, tenant INT NOT NULL, \
             status TEXT NOT NULL, created_at TIMESTAMP NOT NULL)",
        );
        sql(
            cassie,
            session,
            "INSERT INTO orders VALUES \
            (1,99,'open','0002-01-01 00:00:00 BC'),(2,99,'open','0001-01-01 00:00:00 BC'), \
            (3,99,'open','9999-12-31 00:00:00'),(4,99,'open','10000-01-01 00:00:00'), \
            (5,99,'open','10000-01-01 00:00:00')",
        );
        let page = format!(
            "{FEED} AND (created_at < TIMESTAMP '10000-01-01' \
             OR (created_at = TIMESTAMP '10000-01-01' AND id < 5)) {ORDER}"
        );
        let malformed = page.replace("10000-01-01", "invalid");
        index(cassie, session, "created_at");

        // Act
        let result = ids(cassie, session, &page);
        let error = cassie.execute_sql(session, &malformed, vec![]);

        // Assert
        assert_eq!(result, [4, 3, 2, 1]);
        assert!(error.is_err(), "{error:?}");
    });
}

#[test]
fn should_return_a_complete_page_with_a_small_query_budget() {
    // Arrange
    with_fixture_config(
        "cursor_budget",
        |config| config.limits.query_memory_budget_bytes = 64 * 1024,
        |cassie, session| {
            sql(
                cassie,
                session,
                "CREATE TABLE orders (id INT PRIMARY KEY, tenant INT NOT NULL, \
                status TEXT NOT NULL, created_at TIMESTAMP NOT NULL)",
            );
            for id in 1..=36 {
                sql(
                    cassie,
                    session,
                    &format!("INSERT INTO orders VALUES ({id},99,'open','2026-01-01')"),
                );
            }
            index(cassie, session, "created_at");
            let query = format!(
                "{FEED} AND (created_at < TIMESTAMP '2026-01-01' \
                 OR (created_at = TIMESTAMP '2026-01-01' AND id < 4)) \
                 ORDER BY created_at DESC, id DESC LIMIT 2"
            );

            // Act
            let page = ids(cassie, session, &query);

            // Assert
            assert_eq!(page, [3, 2]);
        },
    );
}

#[test]
fn should_match_the_disjunction_for_an_integer_row_cursor_with_ties() {
    // Arrange
    with_fixture("ordered_row_cursor", |cassie, session| {
        seed(cassie, session);
        let page = |predicate: &str| {
            format!("{FEED} AND ({predicate}) ORDER BY tick DESC, id DESC LIMIT 25")
        };
        let row = page("(tick, id) < (2, 35)");
        let or = page("tick < 2 OR (tick = 2 AND id < 35)");
        index(cassie, session, "tick");

        // Act
        let from_row = ids(cassie, session, &row);
        let from_or = ids(cassie, session, &or);

        // Assert
        assert_eq!(from_row, (10..35).rev().collect::<Vec<_>>());
        assert_eq!(from_or, from_row);
    });
}

#[test]
fn should_keep_both_signs_of_zero_in_a_tenant_prefix() {
    // Arrange
    with_fixture("ordered_zero", |cassie, session| {
        sql(cassie, session, "CREATE TABLE zero_tenants (id INT PRIMARY KEY, tenant FLOAT NOT NULL, tick INT NOT NULL)");
        for (id, tenant) in [(1, -0.0), (2, 0.0), (3, -0.0), (4, 0.0)] {
            cassie
                .execute_sql(
                    session,
                    "INSERT INTO zero_tenants VALUES ($1, $2, 3)",
                    vec![Value::Int64(id), Value::Float64(tenant)],
                )
                .expect("insert tenant");
        }
        let query = "SELECT id FROM zero_tenants WHERE tenant = $1 AND \
             (tick < 3 OR (tick = 3 AND id < 4)) ORDER BY tick DESC, id DESC LIMIT 3";
        sql(
            cassie,
            session,
            "CREATE INDEX zero_feed ON zero_tenants (tenant, tick, id)",
        );

        // Act
        let pages = [-0.0, 0.0].map(|zero| {
            cassie
                .execute_sql(session, query, vec![Value::Float64(zero)])
                .expect("query zero prefix")
        });

        // Assert
        for page in pages {
            assert_eq!(
                page.rows(),
                [[Value::Int64(3)], [Value::Int64(2)], [Value::Int64(1)]]
            );
        }
    });
}

#[test]
fn should_report_the_actual_index_work_for_a_direct_first_page() {
    // Arrange
    with_fixture("ordered_first_page", |cassie, session| {
        seed(cassie, session);
        index(cassie, session, "tick");
        let query = format!("{FEED} ORDER BY tick DESC, id DESC LIMIT 25");

        // Act
        let plan = analyze(cassie, session, &query);

        // Assert
        assert!(
            plan.contains("actual_access_path=ordered_bounded_scan"),
            "{plan}"
        );
        assert!(plan.contains("actual_fallback_reason=none"), "{plan}");
        assert_eq!(entries(&plan), 25, "{plan}");
    });
}

#[test]
fn should_read_only_the_requested_first_page_from_a_partial_timestamp_index() {
    // Arrange
    with_fixture("timestamp_first_page", |cassie, session| {
        seed(cassie, session);
        index(cassie, session, "created_at");
        let query = format!("{FEED} {ORDER}");

        // Act
        let plan = analyze(cassie, session, &query);

        // Assert
        assert!(
            plan.contains("actual_access_path=ordered_bounded_scan"),
            "{plan}"
        );
        assert!(plan.contains("actual_fallback_reason=none"), "{plan}");
        assert_eq!(entries(&plan), 25, "{plan}");
    });
}

#[test]
fn should_stream_the_table_after_the_ordered_walk_refuses_its_workspace() {
    // Arrange
    with_fixture("ordered_memory_refusal", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE measured (id BIGINT PRIMARY KEY, tick BIGINT NOT NULL)",
        );
        let rows = (1..=36)
            .map(|id| format!("({id},1)"))
            .collect::<Vec<_>>()
            .join(",");
        sql(
            cassie,
            session,
            &format!("INSERT INTO measured VALUES {rows}"),
        );
        sql(
            cassie,
            session,
            "CREATE INDEX measured_order ON measured (tick,id)",
        );
        let query = "SELECT id FROM measured WHERE tick < 1 OR (tick = 1 AND id < 36) \
             ORDER BY tick DESC,id DESC LIMIT 1";
        let mut limits = cassie.runtime().limits().clone();
        limits.query_memory_budget_bytes = 10 * 1024;
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let before = cassie.metrics();

        // Act
        let page = cassie
            .execute_sql_with_controls(
                session,
                query,
                vec![],
                ExecutionMode::SimpleQuery,
                &controls,
            )
            .expect("streaming fallback");
        let after = cassie.metrics();

        // Assert
        assert_eq!(page.rows(), [[Value::Int64(35)]]);
        assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
        assert_eq!(
            after["read_paths"]["index_candidate_rows"],
            before["read_paths"]["index_candidate_rows"]
        );
        assert_eq!(
            after["read_paths"]["collection_scan_rows"]
                .as_u64()
                .unwrap()
                - before["read_paths"]["collection_scan_rows"]
                    .as_u64()
                    .unwrap(),
            36
        );
    });
}

#[test]
fn should_report_the_collection_scan_after_abandoning_a_sparse_ordered_walk() {
    // Arrange
    with_fixture("sparse_cursor", |cassie, session| {
        seed(cassie, session);
        let query = format!("{FEED} AND payload = 'absent' {ORDER}");
        index(cassie, session, "created_at");

        // Act
        let plan = analyze(cassie, session, &query);

        // Assert
        assert!(plan.contains("actual_rows=0"), "{plan}");
        assert!(
            plan.contains("actual_access_path=collection_scan"),
            "{plan}"
        );
        assert!(!plan.contains("actual_fallback_reason=none"), "{plan}");
        assert!(entries(&plan) > 0, "{plan}");
    });
}

#[test]
fn should_preserve_the_original_filter_for_disjunctions_with_distinct_bounds() {
    // Arrange
    with_fixture("different_bounds", |cassie, session| {
        seed(cassie, session);
        let queries = [
            format!(
                "{FEED} AND (created_at < TIMESTAMP '2026-01-01 00:00:01' \
                OR (created_at = TIMESTAMP '2026-01-01 00:00:03' AND id < 90)) {ORDER}"
            ),
            format!(
                "{FEED} AND (created_at < TIMESTAMP '2026-01-01 00:00:02' \
                OR (created_at = TIMESTAMP '2026-01-01 00:00:02' AND id < 35) OR id > 100) {ORDER}"
            ),
            format!(
                "{FEED} AND (created_at > TIMESTAMP '2026-01-01 00:00:02' \
                OR (created_at = TIMESTAMP '2026-01-01 00:00:02' AND id > 55)) \
                ORDER BY created_at, id LIMIT 25"
            ),
        ];
        let expected = queries.each_ref().map(|query| ids(cassie, session, query));
        index(cassie, session, "created_at");

        // Act
        let indexed = queries.each_ref().map(|query| ids(cassie, session, query));

        // Assert
        assert_eq!(indexed, expected);
        assert_eq!(indexed[0], (65..90).rev().collect::<Vec<_>>());
        assert_eq!(indexed[2], (56..=80).collect::<Vec<_>>());
    });
}

/// Refs #1860.
#[test]
fn should_keep_timestamp_cast_cursor_work_bounded() {
    // Arrange
    with_fixture("cast_timestamp_cursor", |cassie, session| {
        seed(cassie, session);
        index(cassie, session, "created_at");
        let boundary = "'2026-01-01 00:00:02'::timestamp";
        let cursors = [
            format!("(created_at, id) < ({boundary}, 35)"),
            format!("(created_at < {boundary} OR (created_at = {boundary} AND id < 35))"),
        ];

        // Act
        let observed = cursors.map(|cursor| {
            let query = format!("{FEED} AND {cursor} {ORDER}");
            (
                ids(cassie, session, &query),
                analyze(cassie, session, &query),
            )
        });

        // Assert
        let expected = (10..35).rev().collect::<Vec<_>>();
        for (rows, plan) in observed {
            assert_eq!(rows, expected);
            assert!(
                plan.contains("actual_access_path=ordered_bounded_scan"),
                "{plan}"
            );
            assert!(plan.contains("actual_fallback_reason=none"), "{plan}");
            assert!(entries(&plan) <= 32, "{plan}");
        }
    });
}
