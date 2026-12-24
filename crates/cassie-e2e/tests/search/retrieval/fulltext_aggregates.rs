//! An aggregate over a search uses the settings of the searched column's index
//! and reads the table one batch at a time, so it needs no memory for the rows.

use std::time::Instant;

use super::support_sql as support;

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeLimits;
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;

const ROWS: i64 = 600;

/// Too small for all rows of the table, large enough for one batch of them.
const SMALL_BUDGET: usize = 256 * 1024;

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows()
        .to_vec()
}

fn run_within_small_budget(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &str,
) -> Vec<Vec<Value>> {
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: SMALL_BUDGET,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    cassie
        .execute_sql_with_controls(
            session,
            statement,
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        )
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows()
        .to_vec()
}

/// `docs` with a third of its rows in each kind and with each label. Only a
/// stemmed search finds `run` in the even rows and in the label `running shoes`,
/// and `kind` in the names of the kinds 0 and 1.
fn fixture() -> (Cassie, CassieSession) {
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let labels = ["running shoes", "walking boots", "red hats"];
    let rows = (0..ROWS)
        .zip(labels.into_iter().cycle())
        .map(|(id, label)| {
            let verb = if id % 2 == 0 { "runs" } else { "walks" };
            let rare = if id % 200 == 0 { "rare" } else { "plain" };
            format!(
                "({id}, {}, '{label}', 'the shop {verb} {rare} number {id}')",
                id % 3
            )
        })
        .collect::<Vec<_>>();
    for statement in [
        "CREATE TABLE kinds (id INT, name TEXT)".to_owned(),
        "INSERT INTO kinds VALUES (0, 'first kinds'), (1, 'second kinds'), (2, 'third')".to_owned(),
        "CREATE TABLE docs (id INT, kind INT, label TEXT, body TEXT)".to_owned(),
        format!("INSERT INTO docs VALUES {}", rows.join(", ")),
        "CREATE INDEX kinds_name ON kinds USING fulltext (name) WITH (stemming = 'english')"
            .to_owned(),
        "CREATE INDEX docs_label ON docs USING fulltext (label) WITH (stemming = 'english')"
            .to_owned(),
        "CREATE INDEX docs_body ON docs USING fulltext (body) WITH (stemming = 'english')"
            .to_owned(),
    ] {
        run(&cassie, &session, &statement);
    }
    (cassie, session)
}

fn integers<const N: usize>(values: [i64; N]) -> Vec<Value> {
    values.map(Value::Int64).to_vec()
}

#[test]
fn should_aggregate_a_stemmed_search_of_a_table_within_a_small_budget() {
    // Arrange
    let (cassie, session) = fixture();
    let cases = [
        (
            "SELECT count(*), min(id), max(id), sum(id) FROM docs WHERE search(body, 'run')",
            vec![integers([300, 0, 598, 89_700])],
        ),
        (
            "SELECT count(*) FROM docs WHERE search(body, 'run') AND id < 100",
            vec![integers([50])],
        ),
        (
            "SELECT count(*) FILTER (WHERE search(body, 'run')) FROM docs",
            vec![integers([300])],
        ),
        (
            "SELECT count(*) FROM docs WHERE search(body, 'ru*', 'query')",
            vec![integers([300])],
        ),
        (
            "SELECT kind, count(*) FROM docs WHERE search(body, 'run') GROUP BY kind ORDER BY kind",
            vec![integers([0, 100]), integers([1, 100]), integers([2, 100])],
        ),
        (
            "SELECT label, count(*) FROM docs GROUP BY label HAVING search(label, 'run')",
            vec![vec![
                Value::String("running shoes".to_owned()),
                Value::Int64(200),
            ]],
        ),
    ];

    // Act
    let answers = cases
        .each_ref()
        .map(|(statement, _)| run_within_small_budget(&cassie, &session, statement));

    // Assert
    for ((statement, expected), answer) in cases.iter().zip(&answers) {
        assert_eq!(answer, expected, "{statement}");
    }
}

#[test]
fn should_aggregate_a_stemmed_search_of_a_join_within_a_small_budget() {
    // Arrange
    let (cassie, session) = fixture();
    let join = "FROM docs d JOIN kinds k ON d.kind = k.id";
    let cases = [
        (
            format!("SELECT count(*), max(d.id) {join} WHERE search(d.body, 'run')"),
            integers([300, 598]),
        ),
        (
            format!("SELECT count(*) {join} WHERE search(k.name, 'kind')"),
            integers([400]),
        ),
        (
            format!("SELECT count(*) {join} WHERE search(d.body, 'run') OR search(k.name, 'kind')"),
            integers([500]),
        ),
        (
            format!("SELECT count(*) FILTER (WHERE search(d.body, 'run')) {join}"),
            integers([300]),
        ),
        (
            format!("SELECT count(*) {join} WHERE search(d.body, 'ru*', 'query')"),
            integers([300]),
        ),
    ];

    // Act
    let answers = cases
        .each_ref()
        .map(|(statement, _)| run_within_small_budget(&cassie, &session, statement));

    // Assert
    for ((statement, expected), answer) in cases.iter().zip(&answers) {
        assert_eq!(answer, std::slice::from_ref(expected), "{statement}");
    }
}

#[test]
fn should_sum_the_scores_of_a_search_within_a_small_budget() {
    // Arrange
    let (cassie, session) = fixture();
    let score = |row: &Vec<Value>| match row.first() {
        Some(Value::Float64(score)) => *score,
        other => panic!("expected a score, got {other:?}"),
    };
    let scores = run(
        &cassie,
        &session,
        "SELECT search_score(body, 'rare') FROM docs",
    );
    let expected = scores.iter().map(score).sum::<f64>();

    // Act
    let sums = run_within_small_budget(
        &cassie,
        &session,
        "SELECT sum(search_score(body, 'rare')) FROM docs",
    );

    // Assert
    assert!(expected > 0.0, "{expected}");
    assert_eq!(sums.len(), 1);
    let sum = score(&sums[0]);
    assert!((sum - expected).abs() < 1e-9, "{sum} is not {expected}");
}
