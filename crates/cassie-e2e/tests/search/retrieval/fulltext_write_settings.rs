//! `search`, `search_score` and `snippet` in a write use the settings of the
//! searched column's full-text index, as a query of the table does (#2180).

use super::support_sql as support;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use std::time::{Duration, Instant};

const HANG_GUARD: Duration = Duration::from_secs(10);

/// Index options, three bodies, a query and the ids that match it only with
/// those options.
type Case = (
    &'static str,
    [&'static str; 3],
    &'static str,
    &'static [i64],
);

const STEMMED: Case = (
    "stemming = 'english'",
    ["running shoes", "runs fast", "apple"],
    "run",
    &[1, 2],
);

const CASES: [Case; 4] = [
    STEMMED,
    (
        "case_folding = 'false'",
        ["Running late", "running early", "walking"],
        "running",
        &[2],
    ),
    (
        "synonyms = 'sofa,couch'",
        ["a red couch", "a red chair", "two sofa beds"],
        "sofa",
        &[1, 3],
    ),
    (
        "analyzer = 'simple'",
        ["the end", "an end", "the start"],
        "the",
        &[1, 3],
    ),
];

/// Writes that each change the rows of `docs`, or of the rows of `picks` with
/// the same ids, that match the searched text. `$1` stands for that text, which
/// `picks.word` also holds.
const WRITES: [&str; 12] = [
    "UPDATE docs SET flag = 1 WHERE search(body, $1) RETURNING id",
    "DELETE FROM docs WHERE search(body, $1) RETURNING id",
    "UPDATE docs AS d SET flag = 1 FROM picks p \
     WHERE p.id = d.id AND search(d.body, $1) RETURNING d.id",
    "DELETE FROM docs USING picks p \
     WHERE p.id = docs.id AND search(docs.body, $1) RETURNING docs.id",
    "UPDATE picks SET flag = 1 FROM docs d \
     WHERE d.id = picks.id AND search(d.body, $1) RETURNING picks.id",
    "DELETE FROM picks USING docs \
     WHERE docs.id = picks.id AND search(docs.body, $1) RETURNING picks.id",
    "MERGE INTO docs USING picks p ON p.id = docs.id AND search(docs.body, $1) \
     WHEN MATCHED THEN UPDATE SET flag = 1 RETURNING docs.id",
    "MERGE INTO picks USING docs d ON d.id = picks.id \
     WHEN MATCHED AND search(d.body, $1) THEN UPDATE SET flag = 1 \
     WHEN MATCHED THEN DO NOTHING RETURNING picks.id",
    "INSERT INTO docs (id, body) VALUES (1, 'x'), (2, 'x'), (3, 'x') \
     ON CONFLICT (id) DO UPDATE SET flag = 1 WHERE search(docs.body, $1) RETURNING id",
    "WITH gone AS (DELETE FROM docs WHERE search(body, $1) RETURNING id) SELECT id FROM gone",
    "DELETE FROM picks WHERE EXISTS \
     (SELECT 1 FROM docs d WHERE d.id = picks.id AND search(d.body, $1)) RETURNING id",
    "DELETE FROM picks WHERE EXISTS \
     (SELECT 1 FROM docs d WHERE d.id = picks.id AND search(d.body, picks.word)) RETURNING id",
];

fn query(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    params: Vec<Value>,
) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, params)
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    query(cassie, session, sql, Vec::new())
}

/// Runs `sql` with `text` as `$1`.
fn searching(cassie: &Cassie, session: &CassieSession, sql: &str, text: &str) -> Vec<Vec<Value>> {
    query(cassie, session, sql, vec![Value::String(text.to_string())])
}

/// The first column of `rows` as ids, in order.
fn ids(rows: &[Vec<Value>]) -> Vec<i64> {
    let mut ids = rows
        .iter()
        .map(|row| match row.first() {
            Some(Value::Int64(id)) => *id,
            other => panic!("an id, not {other:?}"),
        })
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

/// `docs` with a full-text index of `options`, if any, and `picks` with one row
/// for each of its ids.
fn fixture(options: Option<&str>, bodies: &[&str], word: &str) -> (Cassie, CassieSession) {
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    run(
        &cassie,
        &session,
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, flag INT, score DOUBLE PRECISION)",
    );
    run(
        &cassie,
        &session,
        "CREATE TABLE picks (id INT PRIMARY KEY, word TEXT, flag INT)",
    );
    if let Some(options) = options {
        run(
            &cassie,
            &session,
            &format!("CREATE INDEX docs_body ON docs USING fulltext (body) WITH ({options})"),
        );
    }
    for (id, body) in (1_i64..).zip(bodies) {
        query(
            &cassie,
            &session,
            "INSERT INTO docs (id, body) VALUES ($1, $2)",
            vec![Value::Int64(id), Value::String((*body).to_string())],
        );
        query(
            &cassie,
            &session,
            "INSERT INTO picks (id, word) VALUES ($1, $2)",
            vec![Value::Int64(id), Value::String(word.to_string())],
        );
    }
    (cassie, session)
}

fn stemmed() -> (Cassie, CassieSession) {
    let (options, bodies, text, _) = STEMMED;
    fixture(Some(options), &bodies, text)
}

#[test]
fn should_change_the_rows_that_a_query_of_the_same_search_returns() {
    for (options, bodies, text, expected) in CASES {
        for write in WRITES {
            // Arrange
            let (cassie, session) = fixture(Some(options), &bodies, text);
            let selected = searching(
                &cassie,
                &session,
                "SELECT id FROM docs WHERE search(body, $1)",
                text,
            );

            // Act
            let changed = run(
                &cassie,
                &session,
                &write.replace("$1", &format!("'{text}'")),
            );

            // Assert
            assert_eq!(ids(&selected), expected, "query: {options}");
            assert_eq!(ids(&changed), expected, "{options}: {write}");
        }
    }
}

#[test]
fn should_search_a_correlated_subquery_with_the_column_settings() {
    // Arrange
    let (cassie, session) = stemmed();

    // Act
    let selected = run(
        &cassie,
        &session,
        "SELECT id FROM picks WHERE EXISTS \
         (SELECT 1 FROM docs d WHERE d.id = picks.id AND search(d.body, picks.word))",
    );

    // Assert
    assert_eq!(ids(&selected), STEMMED.3);
}

#[test]
fn should_return_the_search_results_of_a_query_from_a_write() {
    // Arrange
    let (cassie, session) = stemmed();
    let items = "id, search(body, $1), search_score(body, $1), snippet(body, $1)";
    let selected = searching(
        &cassie,
        &session,
        &format!("SELECT {items} FROM docs ORDER BY id"),
        "run",
    );

    // Act
    let mut updated = searching(
        &cassie,
        &session,
        &format!("UPDATE docs SET flag = 1 RETURNING {items}"),
        "run",
    );
    let inserted = searching(
        &cassie,
        &session,
        "INSERT INTO docs (id, body) VALUES (4, 'running far') \
         RETURNING search(body, $1), snippet(body, $1)",
        "run",
    );
    let stored = searching(
        &cassie,
        &session,
        "SELECT search(body, $1), snippet(body, $1) FROM docs WHERE id = 4",
        "run",
    );

    // Assert
    updated.sort_by_key(|row| ids(std::slice::from_ref(row)));
    assert_eq!(updated, selected);
    assert_eq!(inserted, stored);
}

#[test]
fn should_score_an_assignment_as_a_query_does() {
    let (options, bodies, text, _) = STEMMED;
    for options in [Some(options), None] {
        // Arrange
        let (cassie, session) = fixture(options, &bodies, text);
        let selected = searching(
            &cassie,
            &session,
            "SELECT id, search_score(body, $1) FROM docs ORDER BY id",
            "runs",
        );

        // Act
        let mut updated = searching(
            &cassie,
            &session,
            "UPDATE docs SET score = search_score(body, $1) RETURNING id, score",
            "runs",
        );

        // Assert
        updated.sort_by_key(|row| ids(std::slice::from_ref(row)));
        assert_eq!(updated, selected, "{options:?}");
    }
}

/// Runs `statement` while another transaction holds the rows that `held`
/// changed, and commits that transaction once the statement waits. Returns
/// whether it blocked and what it returned.
fn after_the_owner(
    cassie: &Cassie,
    owner: &CassieSession,
    held: &[&str],
    statement: &str,
) -> (bool, Vec<Vec<Value>>) {
    run(cassie, owner, "BEGIN");
    for sql in held {
        run(cassie, owner, sql);
    }
    let waiter = cassie.create_session("tester", None);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| run(cassie, &waiter, statement));
        let started = Instant::now();
        let mut blocked = false;
        while !blocked && !worker.is_finished() && started.elapsed() < HANG_GUARD {
            blocked = cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(1);
            std::thread::yield_now();
        }
        run(cassie, owner, "COMMIT");
        (blocked, worker.join().expect("waiting session"))
    })
}

#[test]
fn should_search_a_row_again_with_the_column_settings_after_a_wait() {
    // Arrange
    let (cassie, owner) = stemmed();
    let held = [
        "UPDATE docs SET body = 'apple pie' WHERE id = 1",
        "UPDATE docs SET body = 'running fast' WHERE id = 2",
    ];

    // Act
    let (blocked, updated) = after_the_owner(
        &cassie,
        &owner,
        &held,
        "UPDATE docs SET flag = 1 WHERE search(body, 'run') RETURNING id",
    );

    // Assert
    assert!(blocked, "the writer must wait for the owner of its rows");
    assert_eq!(ids(&updated), [2]);
}

#[test]
fn should_check_a_conflict_condition_with_the_column_settings_after_a_wait() {
    // Arrange
    let (cassie, owner) = stemmed();
    let held = ["UPDATE docs SET body = 'running late' WHERE id = 1"];

    // Act
    let (blocked, updated) = after_the_owner(
        &cassie,
        &owner,
        &held,
        "INSERT INTO docs (id, body) VALUES (1, 'x') \
         ON CONFLICT (id) DO UPDATE SET flag = 1 WHERE search(docs.body, 'run') RETURNING id",
    );

    // Assert
    assert!(blocked, "the upsert must wait for the owner of the row");
    assert_eq!(ids(&updated), [1]);
}

/// Writes that search `docs.body`, which a stemming index covers, around a
/// query of `other.body`, which no index covers.
const AROUND_A_NESTED_QUERY: [&str; 2] = [
    "INSERT INTO docs (id, body, note) \
     SELECT id + 10, 'x', snippet(body, 'run') FROM other \
     RETURNING id, note, search(body, 'run')",
    "UPDATE docs SET note = (SELECT snippet(body, 'run') FROM other o WHERE o.id = docs.id) \
     WHERE search(body, 'run') \
     RETURNING id, note, search(body, 'run')",
];

#[test]
fn should_search_a_nested_query_with_its_own_settings() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, note TEXT)",
        "CREATE TABLE other (id INT, body TEXT)",
        "CREATE INDEX docs_body ON docs USING fulltext (body) WITH (stemming = 'english')",
        "INSERT INTO docs (id, body) VALUES (1, 'running late')",
        "INSERT INTO other (id, body) VALUES (1, 'running late')",
    ] {
        run(&cassie, &session, statement);
    }
    let plain = run(&cassie, &session, "SELECT snippet(body, 'run') FROM other");

    // Act
    let written = AROUND_A_NESTED_QUERY.map(|statement| run(&cassie, &session, statement));

    // Assert
    assert_eq!(plain, vec![vec![Value::String("running late".to_string())]]);
    let [inserted, updated] = written;
    assert_eq!(inserted[0][1], plain[0][0]);
    assert_eq!(updated[0][1], plain[0][0]);
    assert_eq!(updated[0][2], Value::Bool(true));
}

/// Room for the row that a write changes and the statistics of its searched
/// column, but not for every row of `docs`.
const WRITE_BUDGET: usize = 512 * 1024;

/// `docs` with 200 rows whose unsearched column outgrows [`WRITE_BUDGET`].
fn wide_docs(budget: Option<usize>) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    if let Some(bytes) = budget {
        config.limits.query_memory_budget_bytes = bytes;
    }
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("create Cassie");
    let session = cassie.create_session("tester", None);
    for statement in [
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, filler TEXT, score DOUBLE PRECISION)",
        "CREATE INDEX docs_body ON docs USING fulltext (body) WITH (stemming = 'english')",
    ] {
        run(&cassie, &session, statement);
    }
    let filler = "x".repeat(4096);
    for id in 1..=200_i64 {
        let body = if id % 7 == 0 {
            "running shoes".to_string()
        } else {
            format!("apple pie {id}")
        };
        query(
            &cassie,
            &session,
            "INSERT INTO docs (id, body, filler) VALUES ($1, $2, $3)",
            vec![
                Value::Int64(id),
                Value::String(body),
                Value::String(filler.clone()),
            ],
        );
    }
    (cassie, session)
}

#[test]
fn should_score_in_a_write_over_more_rows_than_fit_in_memory() {
    // Arrange
    let (roomy, roomy_session) = wide_docs(None);
    let (cassie, session) = wide_docs(Some(WRITE_BUDGET));
    let selected = run(
        &roomy,
        &roomy_session,
        "SELECT id, search_score(body, 'run') FROM docs WHERE id = 7",
    );

    // Act
    let updated = run(
        &cassie,
        &session,
        "UPDATE docs SET score = search_score(body, 'run') WHERE id = 7 RETURNING id, score",
    );
    let deleted = run(
        &cassie,
        &session,
        "DELETE FROM docs WHERE id = 14 AND search(body, 'run*', 'query') RETURNING id",
    );

    // Assert
    assert_eq!(updated, selected);
    assert_eq!(ids(&deleted), [14]);
}
