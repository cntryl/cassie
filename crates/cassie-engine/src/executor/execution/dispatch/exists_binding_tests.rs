use super::BINDS;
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
        "CREATE TABLE people (id BIGINT PRIMARY KEY, boss BIGINT, pay BIGINT)",
        "CREATE TABLE visits (id BIGINT PRIMARY KEY, person BIGINT, cost BIGINT)",
        "INSERT INTO people SELECT i, i % 4 + 1, i * 10 FROM generate_series(1, 30) AS g(i)",
        "INSERT INTO visits SELECT i, i % 7 + 1, i FROM generate_series(1, 30) AS g(i)",
    ] {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    (cassie, session)
}

#[test]
fn should_bind_a_correlated_subquery_once_for_all_outer_rows() {
    // Arrange
    let (cassie, session) = fixture();
    let queries = [
        "SELECT p.id, (SELECT sum(v.cost) FROM visits v WHERE v.person = p.id) FROM people p",
        "SELECT p.id FROM people p WHERE p.pay > (SELECT max(v.cost) FROM visits v WHERE v.person = p.id)",
        "SELECT p.id FROM people p WHERE p.id IN (SELECT v.person FROM visits v WHERE v.cost < p.pay)",
        "UPDATE people SET pay = (SELECT count(*) FROM visits v WHERE v.person = people.id)",
    ];

    // Act
    let binds = queries.map(|sql| {
        let before = BINDS.get();
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
        (sql, BINDS.get() - before)
    });

    // Assert
    let over = binds.iter().filter(|(_, binds)| *binds > 4);
    assert_eq!(over.collect::<Vec<_>>(), Vec::<&(&str, usize)>::new());
}

#[test]
fn should_bind_the_same_subquery_text_for_each_scope_it_is_in() {
    // Arrange
    let (cassie, session) = fixture();
    let count = "(SELECT count(*) FROM visits v WHERE v.person = id_or_boss)";
    let sql = format!(
        "SELECT a.n, b.n FROM \
         (SELECT x.id AS k, {count} AS n FROM (SELECT id, id AS id_or_boss FROM people) x) a JOIN \
         (SELECT x.id AS k, {count} AS n FROM (SELECT id, boss AS id_or_boss FROM people) x) b \
         ON a.k = b.k WHERE a.k = 6"
    );

    // Act
    let result = cassie.execute_sql(&session, &sql, Vec::new());

    // Assert
    // Person 6 has the visits 5, 12, 19 and 26, and their boss 3 has 2, 9, 16, 23 and 30.
    let rows = result.expect("both scopes").rows().to_vec();
    assert_eq!(rows, vec![vec![Value::Int64(4), Value::Int64(5)]]);
}
