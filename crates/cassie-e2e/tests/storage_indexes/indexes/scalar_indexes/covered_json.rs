//! An index entry keeps no exact JSON number, so a covering index must not
//! answer for a column that holds one.

use super::*;
use cassie::app::CassieSession;

const DOCUMENT: &str = r#"{"a":12345678901234567890.5,"b":1e400,"c":[0.10]}"#;
const EXACT: &str = "12345678901234567890.5";

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows()
        .to_vec()
}

fn plan_of(cassie: &Cassie, session: &CassieSession, query: &str) -> String {
    match &run(cassie, session, &format!("EXPLAIN {query}"))[0][0] {
        Value::String(plan) => plan.clone(),
        other => panic!("expected a textual plan, got {other:?}"),
    }
}

/// Refs #2905
#[test]
fn should_return_exact_json_numbers_from_a_covering_index() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let queries = [
        "SELECT j FROM exact_json WHERE k = 1",
        "SELECT t FROM exact_json WHERE k = 1",
        "SELECT list FROM exact_json WHERE k = 1",
        "SELECT k, j, t FROM exact_json WHERE k = 1 ORDER BY n DESC LIMIT 1",
    ];
    for statement in [
        "CREATE TABLE exact_json (k INT NOT NULL, n INT NOT NULL, j JSONB, t JSON, list JSONB[])"
            .to_string(),
        format!(
            "INSERT INTO exact_json VALUES \
             (1, 1, '{DOCUMENT}', '{DOCUMENT}', ARRAY['{DOCUMENT}'::jsonb])"
        ),
    ] {
        run(&cassie, &session, &statement);
    }
    let stored = queries.map(|query| run(&cassie, &session, query));
    run(
        &cassie,
        &session,
        "CREATE INDEX exact_json_idx ON exact_json (k, n) INCLUDE (j, t, list)",
    );

    // Act
    let indexed = queries.map(|query| run(&cassie, &session, query));
    let plan = plan_of(&cassie, &session, queries[0]);
    let covered_plan = plan_of(&cassie, &session, "SELECT n FROM exact_json WHERE k = 1");

    // Assert
    for rows in [&stored[0], &stored[1], &stored[3]] {
        assert!(format!("{rows:?}").contains(EXACT), "{rows:?}");
    }
    assert_eq!(indexed, stored);
    assert!(
        plan.contains("index=postgres.public.exact_json_idx"),
        "{plan}"
    );
    assert!(plan.contains("covered_index=false"), "{plan}");
    assert!(
        covered_plan.contains("covered_index=true"),
        "{covered_plan}"
    );
}

/// Refs #2905
#[test]
fn should_return_exact_json_numbers_from_an_ordered_join() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let query = "SELECT facts.id, facts.j, dims.name FROM facts \
                 JOIN dims ON facts.dim = dims.id \
                 WHERE facts.tenant = 7 ORDER BY facts.created DESC LIMIT 2";
    for statement in [
        "CREATE TABLE dims (id INT PRIMARY KEY, name TEXT)".to_string(),
        "INSERT INTO dims VALUES (1, 'one')".to_string(),
        "CREATE TABLE facts (id INT PRIMARY KEY, tenant INT NOT NULL, created INT NOT NULL, \
         dim INT, j JSONB)"
            .to_string(),
        format!("INSERT INTO facts VALUES (1, 7, 1, 1, '{DOCUMENT}'), (2, 7, 2, 1, '{DOCUMENT}')"),
    ] {
        run(&cassie, &session, &statement);
    }
    let stored = run(&cassie, &session, query);
    run(
        &cassie,
        &session,
        "CREATE INDEX facts_feed ON facts (tenant, created DESC) INCLUDE (id, dim, j)",
    );

    // Act
    let indexed = run(&cassie, &session, query);

    // Assert
    assert!(format!("{stored:?}").contains(EXACT), "{stored:?}");
    assert_eq!(indexed, stored);
}
