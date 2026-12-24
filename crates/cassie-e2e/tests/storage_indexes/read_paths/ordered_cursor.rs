//! Ordered pages using a partial index with a tenant prefix and a tied key.

use super::support_read_equivalence::{sql, with_fixture};
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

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
    let rows = (1..=120)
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
        (121,99,'closed',TIMESTAMP '2026-01-01 00:00:02',2,'row'), \
        (122,98,'open',TIMESTAMP '2026-01-01 00:00:02',2,'row')",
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
fn should_seek_the_inclusive_timestamp_bound_and_keep_the_id_tie_breaker() {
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
        assert_eq!(recent, (96..=120).rev().collect::<Vec<_>>());
        assert_eq!(tail, (1..35).rev().collect::<Vec<_>>());
        assert!(
            plan.contains("actual_access_path=ordered_bounded_scan"),
            "{plan}"
        );
        assert!(plan.contains("actual_fallback_reason=none"), "{plan}");
        assert!(entries(&plan) <= 64, "{plan}");
    });
}

#[test]
fn should_return_the_same_tied_page_for_an_integer_row_cursor_and_its_disjunction() {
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
fn should_keep_distinct_bounds_and_other_or_branches_in_the_original_filter() {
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
