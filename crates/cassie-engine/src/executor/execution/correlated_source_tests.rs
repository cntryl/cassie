use super::force_whole_sources;
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

/// Users and orders.
type Size = (u64, u64);

const MANY: Size = (40, 400);
const FEW: Size = (12, 120);

fn fixture((users, orders): Size, indexed: bool) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("fixture");
    let session = cassie.create_session("tester", None);
    let setup = [
        "CREATE TABLE users (id BIGINT PRIMARY KEY, name TEXT, boss BIGINT, floor BIGINT, joined DATE, rate DOUBLE PRECISION)".to_owned(),
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, user_id BIGINT, total BIGINT, day DATE, note TEXT, small SMALLINT)".to_owned(),
        format!("INSERT INTO users SELECT i, CASE WHEN i % 7 = 0 THEN NULL ELSE 'n' || i END, CASE WHEN i % 5 = 0 THEN NULL ELSE i % 9 END, i % 4 * 10, DATE '2026-01-01' + (i % 12)::int, i FROM generate_series(1, {users}) AS g(i)"),
        format!("INSERT INTO orders SELECT i, CASE WHEN i % 11 = 0 THEN NULL ELSE i % 9 + 1 END, i % 37, DATE '2026-01-01' + (i % 20)::int, 'n' || (i % 45), i % 9 FROM generate_series(1, {orders}) AS g(i)"),
    ];
    for sql in setup
        .iter()
        .map(String::as_str)
        .chain(indexed.then_some("CREATE INDEX orders_user ON orders (user_id)"))
    {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    (cassie, session)
}

fn answer(cassie: &Cassie, session: &CassieSession, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    cassie
        .execute_sql(session, sql, Vec::new())
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

fn entries_read(cassie: &Cassie, session: &CassieSession, sql: &str) -> u64 {
    let before = cassie.midge.query_scan_entries_for_diagnostics();
    let rows = answer(cassie, session, sql).expect(sql);
    assert!(!rows.is_empty(), "{sql}");
    cassie.midge.query_scan_entries_for_diagnostics() - before
}

#[test]
fn should_read_the_source_of_a_correlated_subquery_a_fixed_number_of_times() {
    // Arrange
    let (cassie, session) = fixture(MANY, false);
    let queries = [
        "SELECT u.id, (SELECT count(*) FROM orders o WHERE o.user_id = u.id) FROM users u",
        "SELECT u.id, (SELECT max(o.total) FROM orders o WHERE o.user_id = u.id AND o.total > u.floor) FROM users u",
        "SELECT u.id FROM users u WHERE 5 < (SELECT sum(o.total) FROM orders o WHERE o.user_id = u.id)",
        "SELECT u.id FROM users u WHERE 7 IN (SELECT o.total FROM orders o WHERE o.user_id = u.id)",
        "SELECT u.id, ARRAY(SELECT o.id FROM orders o WHERE o.user_id = u.id ORDER BY o.id) FROM users u",
        "SELECT u.id, t.id FROM users u CROSS JOIN LATERAL (SELECT o.id FROM orders o WHERE o.user_id = u.id ORDER BY o.total DESC, o.id LIMIT 2) t",
        "SELECT u.id, t.id FROM users u LEFT JOIN LATERAL (SELECT o.id FROM orders o WHERE o.user_id = u.id ORDER BY o.id LIMIT 1) t ON true",
        "SELECT u.id FROM users u WHERE EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id AND o.total > u.floor)",
        "SELECT o.id FROM orders o WHERE o.total = (SELECT max(p.total) FROM orders p WHERE p.user_id = o.user_id)",
        "UPDATE users SET floor = (SELECT count(*) FROM orders o WHERE o.user_id = users.id) RETURNING id",
    ];

    // Act
    let read = queries.map(|sql| (sql, entries_read(&cassie, &session, sql)));

    // Assert
    let bound = 6 * MANY.1;
    let over = read.iter().filter(|(_, read)| *read >= bound);
    assert_eq!(over.collect::<Vec<_>>(), Vec::<&(&str, u64)>::new());
}

#[test]
fn should_read_only_indexed_rows_for_a_few_outer_rows() {
    // Arrange
    let (cassie, session) = fixture(MANY, true);
    let queries = [
        "SELECT u.id, (SELECT count(*) FROM orders o WHERE o.user_id = u.id) FROM users u WHERE u.id = 7",
        "SELECT u.id, (SELECT max(o.total) FROM orders o WHERE o.user_id = u.id) FROM users u WHERE u.id = 7",
        "SELECT u.id, t.id FROM users u CROSS JOIN LATERAL (SELECT o.id FROM orders o WHERE o.user_id = u.id ORDER BY o.total DESC, o.id LIMIT 2) t WHERE u.id = 7",
        "SELECT u.id FROM users u WHERE u.id = 7 AND EXISTS (SELECT 1 FROM orders o WHERE o.user_id = u.id AND o.total > 3)",
        "SELECT u.id FROM users u WHERE u.id = 7 AND 9 NOT IN (SELECT o.id FROM orders o WHERE o.user_id = u.id)",
    ];

    // Act
    let read = queries.map(|sql| (sql, entries_read(&cassie, &session, sql)));

    // Assert
    let bound = MANY.0 + MANY.1 / 4;
    let over = read.iter().filter(|(_, read)| *read >= bound);
    assert_eq!(over.collect::<Vec<_>>(), Vec::<&(&str, u64)>::new());
}

#[test]
fn should_answer_from_a_part_of_the_source_as_from_all_of_it() {
    // Arrange
    let subqueries = [
        // Aggregates over the matching rows, and over none.
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id",
        "SELECT sum(o.total) FROM orders o WHERE o.user_id = u.id",
        "SELECT max(o.day) FROM orders o WHERE u.id = o.user_id AND o.total < 20",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id HAVING count(*) > 12",
        "SELECT count(DISTINCT o.day) FROM orders o WHERE user_id = u.id",
        "SELECT string_agg(o.note, ',' ORDER BY o.id) FROM orders o WHERE o.user_id = u.boss AND o.note = u.name",
        // Rows in an order.
        "SELECT o.id FROM orders o WHERE o.user_id = u.id ORDER BY o.total DESC, o.id LIMIT 1",
        "SELECT o.id FROM orders o WHERE o.user_id = u.id ORDER BY o.day, o.id OFFSET 2 LIMIT 1",
        "SELECT DISTINCT o.user_id FROM orders o WHERE o.user_id = u.id",
        "SELECT o.id FROM orders o WHERE o.user_id = u.id",
        // Other conditions on the outer row.
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id AND o.total > u.floor",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id OR o.total = u.floor",
        "SELECT count(*) FROM orders o WHERE o.total > u.floor",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id AND (o.total = u.boss OR u.boss IS NULL)",
        "SELECT count(*) + u.id FROM orders o WHERE o.user_id = u.id",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id + 1",
        // Keys of other types, and keys that are NULL.
        "SELECT count(*) FROM orders o WHERE o.day = u.joined",
        "SELECT count(*) FROM orders o WHERE o.note = u.name",
        "SELECT count(*) FROM orders o WHERE o.small = u.id",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.rate",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.boss",
        "SELECT count(*) FROM orders o WHERE o.user_id IS NOT DISTINCT FROM u.boss",
        // Names that both sides have, or that only the outer row has.
        "SELECT count(*) FROM orders WHERE user_id = boss",
        "SELECT count(*) FROM orders o WHERE o.user_id = id",
        "SELECT count(*) FROM users v WHERE v.boss = u.boss AND v.id <> u.id",
        "SELECT count(*) FROM users u WHERE u.id = u.boss",
        // Several relations, some of which read the outer row themselves.
        "SELECT count(*) FROM orders o JOIN users v ON v.id = o.total WHERE o.user_id = u.id",
        "SELECT count(*) FROM orders o LEFT JOIN users v ON v.id = o.total AND v.boss = u.boss WHERE o.user_id = u.id AND v.id IS NULL",
        "SELECT count(*) FROM orders o LEFT JOIN users v ON v.id = o.total WHERE v.boss = u.boss",
        "SELECT t.n FROM (SELECT user_id, count(*) AS n FROM orders GROUP BY user_id) t WHERE t.user_id = u.id",
        "SELECT count(*) FROM (SELECT o.user_id FROM orders o WHERE o.total > u.floor) t WHERE t.user_id = u.id",
        "SELECT count(*) FROM (SELECT o.user_id FROM orders o WHERE o.total > floor) t WHERE t.user_id = u.id",
        "SELECT count(*) FROM orders o CROSS JOIN LATERAL (SELECT o.total + u.floor AS x) t WHERE o.user_id = u.id AND t.x > 30",
        "SELECT count(*) FROM generate_series(1, u.id) AS g(i) WHERE g.i = u.boss",
        "WITH big AS (SELECT user_id FROM orders WHERE total > 20) SELECT count(*) FROM big WHERE big.user_id = u.id",
        "SELECT count(*) FROM c WHERE c.user_id = u.id",
        // Subqueries within the subquery.
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id AND EXISTS (SELECT 1 FROM users v WHERE v.id = o.total AND v.boss = u.boss)",
        "SELECT count(*) FROM orders o WHERE o.user_id = u.id AND o.total = (SELECT max(p.total) FROM orders p WHERE p.user_id = o.user_id)",
        "SELECT (SELECT count(*) FROM users v WHERE v.id = o.total) FROM orders o WHERE o.user_id = u.id ORDER BY o.id LIMIT 1",
        // Set operations and errors.
        "SELECT o.id FROM orders o WHERE o.user_id = u.id AND o.total = 1 UNION SELECT v.id FROM users v WHERE v.id = u.id AND v.id < 5 ORDER BY 1 LIMIT 1",
        "SELECT sum(10 / (o.total - 5)) FROM orders o WHERE o.user_id = u.id",
        "SELECT o.id FROM orders o WHERE o.user_id = u.id AND o.total < 3",
    ];
    let queries = subqueries
        .iter()
        .flat_map(|subquery| {
            [
                format!("WITH c AS (SELECT user_id FROM orders WHERE total < 9) SELECT u.id, ({subquery}) FROM users u ORDER BY u.id"),
                format!("WITH c AS (SELECT user_id FROM orders WHERE total < 9) SELECT u.id, ARRAY({subquery}) FROM users u ORDER BY u.id"),
                format!("WITH c AS (SELECT user_id FROM orders WHERE total < 9) SELECT u.id FROM users u WHERE 4 IN ({subquery}) ORDER BY u.id"),
                format!("WITH c AS (SELECT user_id FROM orders WHERE total < 9) SELECT u.id, EXISTS ({subquery}) FROM users u ORDER BY u.id"),
                format!("WITH c AS (SELECT user_id FROM orders WHERE total < 9) SELECT u.id, t.v FROM users u LEFT JOIN LATERAL ({subquery}) t(v) ON true ORDER BY 1, 2"),
            ]
        })
        .collect::<Vec<_>>();
    let fixtures = [fixture(FEW, false), fixture(FEW, true)];

    // Act
    let answers = queries.iter().map(|sql| {
        let [(plain, plain_session), (indexed, indexed_session)] = &fixtures;
        let whole = force_whole_sources(|| answer(plain, plain_session, sql));
        let part = answer(plain, plain_session, sql);
        let named = answer(indexed, indexed_session, sql);
        (sql, whole, part, named)
    });

    // Assert
    for (sql, whole, part, named) in answers {
        // Two queries that fail for the same other reason would prove nothing.
        if let Err(error) = &whole {
            let is_meant = error.contains("more than one row") || error.contains("division by");
            assert!(is_meant, "{error}: {sql}");
        }
        assert_eq!(whole, part, "without an index: {sql}");
        assert_eq!(whole, named, "with an index: {sql}");
    }
}
