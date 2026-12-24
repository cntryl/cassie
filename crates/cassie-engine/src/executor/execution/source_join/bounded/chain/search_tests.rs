use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;

const SCORES: &str = "SELECT f.id, search_score(f.body, 'alpha') AS lhs,
    search_score(d.body, 'omega') AS rhs
    FROM scored_facts AS f JOIN scored_dims AS d ON d.lookup_id = f.key_id";
const INDEX: &str = "CREATE UNIQUE INDEX scored_lookup ON scored_dims (lookup_id)";

fn fixture(layout: &str) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);
    let facts = format!(
        "CREATE TABLE scored_facts (
            id INTEGER PRIMARY KEY, key_id INTEGER NOT NULL, body TEXT
        ) USING {layout}"
    );
    let dimensions =
        format!("CREATE TABLE scored_dims (lookup_id INTEGER NOT NULL, body TEXT) USING {layout}");
    for statement in [
        facts.as_str(),
        dimensions.as_str(),
        "INSERT INTO scored_facts VALUES (1, 10, 'alpha alpha'), (2, 20, 'beta')",
        "INSERT INTO scored_dims VALUES (10, 'omega'), (20, 'omega gamma')",
    ] {
        cassie
            .execute_sql(&session, statement, vec![])
            .expect("seed");
    }
    (cassie, session)
}

#[test]
fn should_preserve_join_scores_for_overlapping_fields_across_corpus_updates() {
    for layout in ["heap", "columnar"] {
        // Arrange
        let (cassie, session) = fixture(layout);
        let query = format!("{SCORES} WHERE f.id = 1");
        let ordinary = format!("{SCORES} ORDER BY f.id");
        let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).expect("score");
        let unindexed = run(&query);
        let initial_corpus = run(&ordinary);

        // Act
        run(INDEX);
        let indexed = run(&query);
        let indexed_join = cassie.runtime.snapshot().joins;
        run("INSERT INTO scored_facts VALUES (3, 20, 'alpha')");
        let changed = run(&query);
        let changed_corpus = run(&ordinary);
        let facts_alone =
            run("SELECT search_score(body, 'alpha') FROM scored_facts ORDER BY id LIMIT 1");
        run("INSERT INTO scored_dims VALUES (30, 'delta')");
        let grown_dims = run(&query);
        let dims_alone =
            run("SELECT search_score(body, 'omega') FROM scored_dims ORDER BY lookup_id LIMIT 1");

        // Assert
        assert_eq!(initial_corpus.rows().len(), 2);
        assert_eq!(changed_corpus.rows().len(), 3);
        assert_eq!(unindexed.rows(), &initial_corpus.rows()[..1], "{layout}");
        assert_eq!(indexed.rows(), unindexed.rows(), "{layout}");
        assert_ne!(indexed_join.last_strategy, "indexed_join_chain");
        assert_eq!(changed.rows(), &changed_corpus.rows()[..1], "{layout}");
        assert_ne!(changed.rows()[0][1], indexed.rows()[0][1], "{layout}");
        // Each side scores against its own table: a new fact leaves the corpus
        // of the dimensions as it was, also when it repeats one of its rows.
        assert_eq!(changed.rows()[0][1], facts_alone.rows()[0][0], "{layout}");
        assert_eq!(changed.rows()[0][2], indexed.rows()[0][2], "{layout}");
        assert_ne!(grown_dims.rows()[0][2], changed.rows()[0][2], "{layout}");
        assert_eq!(grown_dims.rows()[0][2], dims_alone.rows()[0][0], "{layout}");
    }
}

#[test]
fn should_decline_a_join_requiring_expanded_vocabulary_but_keep_literal_snippets_indexed() {
    // Arrange
    let (cassie, session) = fixture("heap");
    cassie.execute_sql(&session, INDEX, vec![]).expect("index");
    let query = "SELECT snippet(d.body, $1, 'query') AS excerpt
        FROM scored_facts AS f JOIN scored_dims AS d ON d.lookup_id = f.key_id
        WHERE f.id = 1";
    let run = |text: &str| {
        cassie
            .execute_sql(&session, query, vec![Value::String(text.into())])
            .expect("snippet")
    };

    // Act
    let expanded = run("ome*");
    let expanded_strategy = cassie.runtime.snapshot().joins.last_strategy;
    let literal = run("omega");
    let literal_strategy = cassie.runtime.snapshot().joins.last_strategy;

    // Assert
    assert_eq!(
        expanded.rows(),
        &[vec![Value::String("<mark>omega</mark>".into())]]
    );
    assert_eq!(literal.rows(), expanded.rows());
    assert_ne!(expanded_strategy, "indexed_join_chain");
    assert_eq!(literal_strategy, "indexed_join_chain");
}
