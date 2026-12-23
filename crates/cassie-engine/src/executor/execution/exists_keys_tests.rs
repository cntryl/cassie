use super::{force_a_run_for_each_row, runs};
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("fixture");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE people (id BIGINT PRIMARY KEY, name TEXT, boss BIGINT, born DATE, code CHAR(4), rate DOUBLE PRECISION)",
        "CREATE TABLE visits (id BIGINT PRIMARY KEY, person BIGINT, name TEXT, cost BIGINT, day DATE, code CHAR(4), small SMALLINT)",
        "INSERT INTO people SELECT i, CASE WHEN i % 7 = 0 THEN NULL ELSE 'n' || i END, CASE WHEN i % 5 = 0 THEN NULL ELSE i % 9 END, DATE '2026-01-01' + (i % 12)::int, 'c' || (i % 6), i FROM generate_series(1, 40) AS g(i)",
        "INSERT INTO visits SELECT i, CASE WHEN i % 6 = 0 THEN NULL ELSE i % 25 END, 'n' || (i % 25 + i % 2), i % 10, DATE '2026-01-01' + (i % 20)::int, 'c' || (i % 3), i % 30 FROM generate_series(1, 50) AS g(i)",
    ] {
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

#[test]
fn should_run_a_correlated_exists_once_for_many_rows() {
    // Arrange
    let (cassie, session) = fixture();
    let queries = [
        "SELECT p.id FROM people p WHERE EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id)",
        "SELECT p.id FROM people p WHERE NOT EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id)",
        "SELECT p.id FROM people p WHERE EXISTS (SELECT 1 FROM visits v WHERE p.id = v.person AND v.cost > 3)",
        "SELECT p.id FROM people p WHERE EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND v.name = p.name)",
        "SELECT p.id, EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id) FROM people p",
        "SELECT p.id FROM people p WHERE p.id > 1 AND (p.boss = 3 OR EXISTS (SELECT 1 FROM visits WHERE person = p.id))",
        "SELECT p.boss FROM people p GROUP BY p.boss HAVING EXISTS (SELECT 1 FROM visits v WHERE v.person = p.boss)",
        "DELETE FROM people WHERE NOT EXISTS (SELECT 1 FROM visits v WHERE v.person = people.id) RETURNING id",
        "UPDATE people SET name = 'seen' WHERE EXISTS (SELECT 1 FROM visits v WHERE v.person = people.id) RETURNING id",
        "UPDATE people SET name = 'both' FROM visits w WHERE w.id = people.id AND EXISTS (SELECT 1 FROM visits v WHERE v.person = people.id) RETURNING people.id",
        "DELETE FROM visits USING people p WHERE p.id = visits.id AND NOT EXISTS (SELECT 1 FROM people q WHERE q.boss = p.id) RETURNING visits.id",
    ];

    // Act
    let counted = queries.map(|sql| {
        let before = runs();
        let rows = answer(&cassie, &session, sql).expect(sql);
        assert!(!rows.is_empty(), "{sql}");
        (sql, runs() - before)
    });

    // Assert
    for (sql, runs) in counted {
        assert!(runs <= 3, "{runs} runs of the subquery for {sql}");
    }
}

#[test]
fn should_answer_a_correlated_exists_as_a_run_for_each_row_does() {
    // Arrange
    let (cassie, session) = fixture();
    let filters = [
        // Plain keys, in either order, with and without qualifiers.
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id)",
        "NOT EXISTS (SELECT 1 FROM visits v WHERE p.id = v.person)",
        "EXISTS (SELECT 1 FROM visits WHERE person = p.id)",
        "EXISTS (SELECT 1 FROM visits WHERE person = boss)",
        "EXISTS (SELECT * FROM visits v WHERE v.name = p.name)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.day = p.born AND v.cost = 4)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.boss AND v.day = p.born)",
        "NOT EXISTS (SELECT 1 FROM visits v WHERE v.person = p.boss AND v.name = p.name)",
        // Keys of different types.
        "EXISTS (SELECT 1 FROM visits v WHERE v.small = p.id)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.rate)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.code = p.code)",
        // A name that both sides have belongs to the subquery.
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = id)",
        "EXISTS (SELECT 1 FROM visits WHERE cost = id)",
        "EXISTS (SELECT 1 FROM people WHERE people.boss = p.id)",
        "EXISTS (SELECT 1 FROM people p WHERE p.id = p.boss)",
        // Conditions that need the outer row for more than a key.
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND v.cost > p.boss)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person + 1 = p.id)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id OR v.cost = 1)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person < p.id)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person IS NOT DISTINCT FROM p.boss)",
        // Subqueries whose other clauses decide whether they have a row.
        "EXISTS (SELECT count(*) FROM visits v WHERE v.person = p.id)",
        "EXISTS (SELECT v.cost FROM visits v WHERE v.person = p.id GROUP BY v.cost HAVING count(*) > 1)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id LIMIT 0)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id LIMIT 5)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id OFFSET 1)",
        "EXISTS (SELECT DISTINCT v.name FROM visits v WHERE v.person = p.id ORDER BY v.name)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id UNION SELECT 1 FROM people q WHERE q.boss = p.id)",
        // Other relations in the subquery.
        "EXISTS (SELECT 1 FROM visits v JOIN people q ON q.id = v.person WHERE q.boss = p.id)",
        "EXISTS (SELECT 1 FROM visits v LEFT JOIN people q ON q.id = v.cost WHERE v.person = p.id AND q.id IS NULL)",
        "EXISTS (SELECT 1 FROM (SELECT person, max(cost) AS top FROM visits GROUP BY person) t WHERE t.person = p.id AND t.top > 5)",
        "EXISTS (WITH big AS (SELECT person FROM visits WHERE cost > 5) SELECT 1 FROM big WHERE big.person = p.id)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND EXISTS (SELECT 1 FROM people q WHERE q.id = v.cost))",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND EXISTS (SELECT 1 FROM people q WHERE q.id = v.cost AND q.boss = p.boss))",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND v.cost IN (SELECT q.boss FROM people q))",
        // One that does not read the outer row, beside one that does.
        "EXISTS (SELECT 1 FROM visits WHERE cost = 9) AND EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id)",
        "EXISTS (SELECT 1 FROM visits WHERE cost = 99) OR EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id)",
        // Errors reach the statement either way.
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.id AND 10 / (v.cost - 4) > 1)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.person = p.missing)",
        "EXISTS (SELECT 1 FROM missing v WHERE v.person = p.id)",
        "EXISTS (SELECT 1 FROM visits v WHERE v.name = p.id)",
    ];
    let queries = filters
        .iter()
        .flat_map(|filter| {
            [
                format!("SELECT p.id FROM people p WHERE {filter} ORDER BY p.id"),
                format!("SELECT p.id, {filter} FROM people p ORDER BY p.id"),
            ]
        })
        .chain([
            "SELECT u.id FROM people u WHERE EXISTS (SELECT 1 FROM visits v WHERE v.person = u.id) UNION ALL SELECT u.id FROM visits u WHERE EXISTS (SELECT 1 FROM visits v WHERE v.person = u.id) ORDER BY 1".to_owned(),
            "WITH v AS (SELECT person FROM visits WHERE cost < 5) SELECT p.id FROM people p WHERE EXISTS (SELECT 1 FROM v WHERE v.person = p.id) ORDER BY p.id".to_owned(),
            "SELECT p.id, q.id FROM people p JOIN people q ON q.id = p.boss WHERE EXISTS (SELECT 1 FROM visits v WHERE v.person = q.id AND v.day = p.born) ORDER BY p.id".to_owned(),
        ])
        .collect::<Vec<_>>();

    // Act
    let answers = queries.iter().map(|sql| {
        let keyed = answer(&cassie, &session, sql);
        let each = force_a_run_for_each_row(|| answer(&cassie, &session, sql));
        (sql, keyed, each)
    });

    // Assert
    for (sql, keyed, each) in answers {
        assert_eq!(keyed, each, "{sql}");
    }
}
