//! `hybrid_score` ranks every row that matches the text, so a vector index
//! never removes a row from a hybrid page. The expected page of each statement
//! comes from the same rows in a table without any index.

use cassie::app::{Cassie, CassieSession};
use cassie::catalog::{IndexKind, IndexMeta};
use cassie::types::Value;
use serde_json::json;

use crate::support_sql;
use crate::support_vector_filtered::uncached_config;

const PAGE: &str = "SELECT _id, hybrid_score(search_score(body, 'alpha'), \
                    vector_score(embedding, '[1,0]')) AS score";
const IVFFLAT: &str = "ivfflat (embedding vector_l2_ops) WITH (lists = 2)";
const HNSW: &str = "hnsw (embedding vector_l2_ops) WITH (m = 16, ef_construction = 200)";
const FILTERS: [&str; 5] = [
    "",
    "WHERE search(body, 'alpha')",
    "WHERE status = 'keep'",
    "WHERE search(body, 'alpha') AND status = 'keep'",
    "WHERE body <> 'other words'",
];

struct Row {
    id: String,
    body: &'static str,
    embedding: [f32; 2],
    status: &'static str,
}

fn row(id: &str, body: &'static str, embedding: [f32; 2], status: &'static str) -> Row {
    Row {
        id: id.to_owned(),
        body,
        embedding,
        status,
    }
}

/// Three rows match the text. `near` is at the query vector; `far` and
/// `strong` are on the other side, behind 18 rows that match nothing. `strong`
/// repeats the word often enough to score best.
fn corpus() -> Vec<Row> {
    let mut rows = vec![
        row("near", "alpha near", [1.0, 0.0], "keep"),
        row("far", "alpha far", [-1.0, 0.0], "keep"),
        row("strong", "alpha alpha alpha", [-1.0, 0.01], "skip"),
    ];
    rows.extend((1..19_u8).map(|number| {
        row(
            &format!("other-{number:02}"),
            "other words",
            [1.0, f32::from(number) * 0.01],
            "keep",
        )
    }));
    rows
}

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
}

/// A table holding `rows`, with a full-text index and `vector_index` when one
/// is named, and no index at all otherwise.
fn create_table(
    cassie: &Cassie,
    session: &CassieSession,
    table: &str,
    rows: &[Row],
    vector_index: Option<&str>,
) {
    run(
        cassie,
        session,
        &format!("CREATE TABLE {table} (body TEXT, embedding VECTOR(2), status TEXT)"),
    );
    let collection = support_sql::canonical_test_collection(cassie, table);
    let documents = rows
        .iter()
        .map(|row| {
            (
                Some(row.id.clone()),
                json!({"body": row.body, "embedding": row.embedding, "status": row.status}),
            )
        })
        .collect();
    cassie
        .midge
        .put_fresh_documents(&collection, documents)
        .expect("seed rows");
    if let Some(method) = vector_index {
        run(
            cassie,
            session,
            &format!("CREATE INDEX {table}_body ON {table} USING fulltext (body)"),
        );
        run(
            cassie,
            session,
            &format!("CREATE INDEX {table}_vector ON {table} USING {method}"),
        );
    }
}

/// `window` bounds how many nearest vectors an ANN read returns.
fn open(rows: &[Row], window: usize) -> (Cassie, CassieSession) {
    let mut config = uncached_config();
    config.limits.adaptive_candidate_max = window;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    create_table(&cassie, &session, "exact", rows, None);
    create_table(&cassie, &session, "ivf", rows, Some(IVFFLAT));
    create_table(&cassie, &session, "graph", rows, Some(HNSW));
    (cassie, session)
}

fn statement(table: &str, filter: &str, limit: usize) -> String {
    format!("{PAGE} FROM {table} {filter} ORDER BY score DESC LIMIT {limit}")
}

fn page(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<(String, f64)> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .iter()
        .map(|row| match (&row[0], &row[1]) {
            (Value::String(id), Value::Float64(score)) => (id.clone(), *score),
            other => panic!("unexpected row {other:?}"),
        })
        .collect()
}

fn ids(page: &[(String, f64)]) -> Vec<&str> {
    page.iter().map(|(id, _)| id.as_str()).collect()
}

fn assert_same_page(actual: &[(String, f64)], expected: &[(String, f64)], context: &str) {
    assert_eq!(ids(actual), ids(expected), "{context}");
    for ((_, actual), (_, expected)) in actual.iter().zip(expected) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "{context}: {actual} != {expected}"
        );
    }
}

fn hybrid_counter(cassie: &Cassie, name: &str) -> u64 {
    cassie.metrics()["hybrid"][name]
        .as_u64()
        .expect("hybrid counter")
}

fn analyzed(cassie: &Cassie, session: &CassieSession, sql: &str) -> String {
    let result = cassie
        .execute_sql(session, &format!("EXPLAIN ANALYZE {sql}"), vec![])
        .unwrap_or_else(|error| panic!("EXPLAIN ANALYZE {sql}: {error}"));
    let Value::String(plan) = &result.rows()[0][0] else {
        panic!("plan must be text");
    };
    plan.clone()
}

#[test]
fn should_return_the_match_of_each_ivfflat_list() {
    // Arrange
    let rows = vec![
        row("near", "alpha near", [1.0, 0.0], "keep"),
        row("one", "other words", [1.0, 0.01], "keep"),
        row("two", "other words", [0.99, 0.0], "keep"),
        row("far", "alpha far", [-1.0, 0.0], "keep"),
        row("three", "other words", [-1.0, 0.01], "keep"),
        row("four", "other words", [-0.99, 0.0], "keep"),
    ];
    let (cassie, session) = open(&rows, 100_000);

    for filter in ["", "WHERE search(body, 'alpha')"] {
        // Act
        let actual = page(&cassie, &session, &statement("ivf", filter, 2));

        // Assert
        assert_eq!(ids(&actual), ["near", "far"], "{filter}");
    }
}

#[test]
fn should_rank_the_same_rows_as_without_a_vector_index() {
    // Arrange
    let (cassie, session) = open(&corpus(), 8);

    for filter in FILTERS {
        for limit in [1, 2, 3, 8] {
            let expected = page(&cassie, &session, &statement("exact", filter, limit));
            for table in ["ivf", "graph"] {
                // Act
                let actual = page(&cassie, &session, &statement(table, filter, limit));

                // Assert
                assert_same_page(&actual, &expected, &format!("{table} {filter} {limit}"));
            }
        }
    }
    let best = page(&cassie, &session, &statement("exact", "", 3));
    assert_eq!(ids(&best), ["strong", "near", "far"]);
}

#[test]
fn should_return_no_rows_when_no_row_matches_the_text() {
    // Arrange
    let (cassie, session) = open(&corpus(), 8);
    let unmatched = |table: &str| statement(table, "", 3).replace("'alpha'", "'zebra'");

    for table in ["exact", "ivf", "graph"] {
        // Act
        let actual = page(&cassie, &session, &unmatched(table));

        // Assert
        assert!(actual.is_empty(), "{table}: {actual:?}");
    }
}

#[test]
fn should_fetch_only_the_text_matches_for_a_search_filter() {
    // Arrange
    let (cassie, session) = open(&corpus(), 8);
    let fetches = hybrid_counter(&cassie, "candidate_row_fetches_total");
    let fallbacks = hybrid_counter(&cassie, "row_scan_fallback_total");

    // Act
    let actual = page(
        &cassie,
        &session,
        &statement("ivf", "WHERE search(body, 'alpha')", 8),
    );

    // Assert
    assert_eq!(ids(&actual), ["strong", "near", "far"]);
    assert_eq!(
        hybrid_counter(&cassie, "candidate_row_fetches_total") - fetches,
        3
    );
    assert_eq!(
        hybrid_counter(&cassie, "row_scan_fallback_total"),
        fallbacks
    );
    assert!(!analyzed(
        &cassie,
        &session,
        &statement("ivf", "WHERE search(body, 'alpha')", 8)
    )
    .contains("hybrid_fallback="));
}

#[test]
fn should_show_the_exact_fallback_over_the_candidate_cap() {
    // Arrange
    let (cassie, session) = open(&corpus(), 2);
    let expected = page(&cassie, &session, &statement("exact", "", 2));
    let rejections = hybrid_counter(&cassie, "candidate_budget_rejections_total");

    // Act
    let actual = page(&cassie, &session, &statement("ivf", "", 2));
    let plan = analyzed(&cassie, &session, &statement("ivf", "", 2));

    // Assert
    assert_same_page(&actual, &expected, "over the cap");
    assert!(plan.contains("hybrid_fallback=candidate-budget"), "{plan}");
    assert!(hybrid_counter(&cassie, "candidate_budget_rejections_total") > rejections);
}

/// Matching rows whose vectors together outgrow `WIDE_BUDGET`.
const WIDE_ROWS: u16 = 96;
const WIDE_DIMENSIONS: usize = 256;
const WIDE_BUDGET: usize = 512 * 1024;

/// A table of rows that all have the text `body`, farther from the query vector
/// the higher their number. Every second row is kept.
fn create_wide_table(cassie: &Cassie, session: &CassieSession, body: &str) {
    run(
        cassie,
        session,
        &format!("CREATE TABLE wide (body TEXT, embedding VECTOR({WIDE_DIMENSIONS}), status TEXT)"),
    );
    let collection = support_sql::canonical_test_collection(cassie, "wide");
    let documents = (1..=WIDE_ROWS)
        .map(|number| {
            let mut embedding = vec![0.0_f32; WIDE_DIMENSIONS];
            embedding[0] = 1.0;
            embedding[1] = f32::from(number) * 0.01;
            let status = if number % 2 == 0 { "keep" } else { "skip" };
            (
                Some(format!("w{number:03}")),
                json!({"body": body, "embedding": embedding, "status": status}),
            )
        })
        .collect();
    cassie
        .midge
        .put_fresh_documents(&collection, documents)
        .expect("seed rows");
}

/// The index is built below the statement budget.
fn index_wide_table(cassie: &Cassie) {
    let fulltext = IndexMeta {
        definition_semantics_version: 0,
        collection: support_sql::canonical_test_collection(cassie, "wide"),
        name: "wide_body".to_owned(),
        field: "body".to_owned(),
        fields: vec!["body".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::FullText,
        unique: false,
        options: std::collections::BTreeMap::new(),
    };
    cassie.midge.put_index(&fulltext).expect("full-text index");
    cassie.catalog.register_index(fulltext);
}

/// The wide table without its text index, within `WIDE_BUDGET`.
fn open_wide(candidate_max: usize, body: &str) -> (Cassie, CassieSession) {
    let mut config = uncached_config();
    config.limits.query_memory_budget_bytes = WIDE_BUDGET;
    config.limits.adaptive_candidate_max = candidate_max;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    create_wide_table(&cassie, &session, body);
    (cassie, session)
}

fn wide_statement(filter: &str) -> String {
    let mut query = vec!["0"; WIDE_DIMENSIONS];
    query[0] = "1";
    format!(
        "SELECT _id, hybrid_score(search_score(body, 'alpha'), \
         vector_score(embedding, '[{}]')) AS score FROM wide {filter} ORDER BY score DESC LIMIT 3",
        query.join(",")
    )
}

#[test]
fn should_rank_matches_whose_rows_outgrow_the_query_memory_budget() {
    // Arrange
    let (cassie, session) = open_wide(100_000, "alpha word");
    index_wide_table(&cassie);

    // Act
    let all = page(&cassie, &session, &wide_statement(""));
    let kept = page(&cassie, &session, &wide_statement("WHERE status = 'keep'"));

    // Assert
    assert_eq!(ids(&all), ["w001", "w002", "w003"]);
    assert_eq!(ids(&kept), ["w002", "w004", "w006"]);
    assert_eq!(hybrid_counter(&cassie, "row_scan_fallback_total"), 0);
}

#[test]
fn should_scan_the_rows_over_the_candidate_cap_within_the_query_memory_budget() {
    // Arrange
    let (within, within_session) = open_wide(100_000, "alpha word");
    index_wide_table(&within);
    let (over, over_session) = open_wide(8, "alpha word");
    index_wide_table(&over);

    for filter in ["", "WHERE status = 'keep'", "WHERE search(body, 'alpha')"] {
        let statement = wide_statement(filter);
        let expected = page(&within, &within_session, &statement);

        // Act
        let actual = page(&over, &over_session, &statement);

        // Assert
        assert_same_page(&actual, &expected, filter);
        let plan = analyzed(&over, &over_session, &statement);
        assert!(plan.contains("hybrid_fallback=candidate-budget"), "{plan}");
    }
}

#[test]
fn should_scan_the_rows_without_a_text_index_within_the_query_memory_budget() {
    // Arrange
    let (indexed, indexed_session) = open_wide(100_000, "alpha word");
    index_wide_table(&indexed);
    let (plain, plain_session) = open_wide(100_000, "alpha word");

    for filter in ["", "WHERE status = 'keep'"] {
        let statement = wide_statement(filter);
        let expected = page(&indexed, &indexed_session, &statement);

        // Act
        let actual = page(&plain, &plain_session, &statement);

        // Assert
        assert_same_page(&actual, &expected, filter);
    }
}

#[test]
fn should_scan_the_rows_when_the_postings_outgrow_the_query_memory_budget() {
    // Arrange
    let words = (0..200).map(|word| format!("word{word:03}"));
    let body = std::iter::once("alpha".to_owned())
        .chain(words)
        .collect::<Vec<_>>()
        .join(" ");
    let (cassie, session) = open_wide(100_000, &body);
    index_wide_table(&cassie);
    let statement = wide_statement("");

    // Act
    let actual = page(&cassie, &session, &statement);
    let plan = analyzed(&cassie, &session, &statement);

    // Assert
    assert_eq!(ids(&actual), ["w001", "w002", "w003"]);
    assert!(plan.contains("hybrid_fallback=candidate-budget"), "{plan}");
}

/// The rows of the corpus in `plain` and, under names that need quotes, in
/// `quoted`.
fn create_quoted_table(cassie: &Cassie, session: &CassieSession) {
    let rows = corpus();
    create_table(cassie, session, "plain", &rows, None);
    run(
        cassie,
        session,
        "CREATE TABLE quoted (\"Body\" TEXT, \"e.mbedding\" VECTOR(2), \"Status\" TEXT)",
    );
    let documents = rows
        .iter()
        .map(|row| {
            (
                Some(row.id.clone()),
                json!({"Body": row.body, "e.mbedding": row.embedding, "Status": row.status}),
            )
        })
        .collect();
    cassie
        .midge
        .put_fresh_documents(
            &support_sql::canonical_test_collection(cassie, "quoted"),
            documents,
        )
        .expect("seed rows");
}

/// `statement` for the table `quoted`.
fn quoted(statement: &str) -> String {
    statement
        .replace("plain", "quoted")
        .replace("body", "\"Body\"")
        .replace("embedding", "\"e.mbedding\"")
        .replace("status", "\"Status\"")
}

#[test]
fn should_rank_columns_whose_names_need_quotes_as_plain_ones() {
    // Arrange
    let mut config = uncached_config();
    config.limits.adaptive_candidate_max = 2;
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    create_quoted_table(&cassie, &session);

    for index in ["", "CREATE INDEX plain_text ON plain USING fulltext (body)"] {
        if !index.is_empty() {
            run(&cassie, &session, index);
            run(&cassie, &session, &quoted(index));
        }
        for own_rows in [false, true] {
            run(&cassie, &session, "BEGIN");
            if own_rows {
                let update = "UPDATE plain SET status = 'keep' WHERE body = 'alpha alpha alpha'";
                run(&cassie, &session, update);
                run(&cassie, &session, &quoted(update));
            }
            for filter in FILTERS {
                let statement = statement("plain", filter, 2);
                let expected = page(&cassie, &session, &statement);

                // Act
                let actual = page(&cassie, &session, &quoted(&statement));

                // Assert
                assert_eq!(expected.len(), 2, "{filter}");
                assert_same_page(&actual, &expected, &format!("{index} {own_rows} {filter}"));
            }
            run(&cassie, &session, "ROLLBACK");
        }
    }
}

#[test]
fn should_score_joined_columns_whose_names_need_quotes_as_plain_ones() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(uncached_config()).expect("cassie");
    support_sql::install_vector_extension(&cassie);
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    create_quoted_table(&cassie, &session);
    run(&cassie, &session, "CREATE TABLE marks (mark TEXT)");
    run(&cassie, &session, "INSERT INTO marks VALUES ('keep')");
    let statement = "SELECT t._id, hybrid_score(search_score(t.body, 'alpha'), \
                     vector_score(t.embedding, '[1,0]')) AS score \
                     FROM plain t JOIN marks ON t.status = marks.mark \
                     WHERE search(t.body, 'alpha') ORDER BY score DESC LIMIT 5";
    let expected = page(&cassie, &session, statement);

    // Act
    let actual = page(&cassie, &session, &quoted(statement));

    // Assert
    assert_eq!(ids(&expected), ["near", "far"]);
    assert_same_page(&actual, &expected, statement);
}
