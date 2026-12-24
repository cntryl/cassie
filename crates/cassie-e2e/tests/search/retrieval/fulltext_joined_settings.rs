//! A column of a joined or derived relation searches with its table's full-text
//! index options and scores against its table, as a query of the table alone does.

use std::time::Instant;

use super::support_sql as support;

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeLimits;
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

/// Index options, three bodies, a query and the ids that match it only with
/// those options.
type Case = (
    &'static str,
    [&'static str; 3],
    &'static str,
    &'static [i64],
);

const CASES: [Case; 6] = [
    (
        "stemming = 'english'",
        ["running shoes", "walking boots", "the running club"],
        "run",
        &[1, 3],
    ),
    (
        "synonyms = 'sofa,couch'",
        ["a red couch", "a red chair", "two sofa beds"],
        "sofa",
        &[1, 3],
    ),
    (
        "accent_folding = 'true'",
        ["Caf\u{e9} society", "tea house", "cafe corner"],
        "cafe",
        &[1, 3],
    ),
    (
        "case_folding = 'false'",
        ["Running late", "running early", "walking"],
        "running",
        &[2],
    ),
    (
        "tokenizer = 'whitespace'",
        ["alpha-beta release", "alpha release", "beta"],
        "alpha",
        &[2],
    ),
    (
        "analyzer = 'simple'",
        ["the end", "an end", "the start"],
        "the",
        &[1, 3],
    ),
];

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    query(cassie, session, sql, Vec::new())
}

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

fn table(cassie: &Cassie, session: &CassieSession, name: &str, options: &str, bodies: &[&str]) {
    run(
        cassie,
        session,
        &format!("CREATE TABLE {name} (id INT, owner INT, body TEXT)"),
    );
    run(
        cassie,
        session,
        &format!("CREATE INDEX {name}_ft ON {name} USING fulltext (body) WITH ({options})"),
    );
    for (position, body) in bodies.iter().enumerate() {
        let id = i64::try_from(position).expect("a small position") + 1;
        query(
            cassie,
            session,
            &format!("INSERT INTO {name} (id, owner, body) VALUES ($1, $2, $3)"),
            vec![
                Value::Int64(id),
                Value::Int64(if id == 2 { 2 } else { 1 }),
                Value::String((*body).to_string()),
            ],
        );
    }
}

/// `notes` with `options`, and two owners: notes 1 and 3 belong to the first.
fn fixture(options: &str, bodies: &[&str]) -> (Cassie, CassieSession) {
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    table(&cassie, &session, "notes", options, bodies);
    run(&cassie, &session, "CREATE TABLE owners (id INT, name TEXT)");
    run(
        &cassie,
        &session,
        "INSERT INTO owners (id, name) VALUES (1, 'ann'), (2, 'bob')",
    );
    run(
        &cassie,
        &session,
        "CREATE VIEW note_view AS SELECT * FROM notes",
    );
    (cassie, session)
}

fn stemmed() -> (Cassie, CassieSession) {
    let (options, bodies, _, _) = CASES[0];
    fixture(options, &bodies)
}

/// The id, score and snippet of each match of `text` in `source`, whose
/// searched relation is `n`.
fn matches(
    cassie: &Cassie,
    session: &CassieSession,
    with: &str,
    source: &str,
    text: &str,
) -> Vec<Vec<Value>> {
    query(
        cassie,
        session,
        &format!(
            "{with}SELECT n.id, search_score(n.body, $1), snippet(n.body, $1) FROM {source} \
             WHERE search(n.body, $1) ORDER BY n.id"
        ),
        vec![Value::String(text.to_string())],
    )
}

fn ids(rows: &[Vec<Value>]) -> Vec<Value> {
    rows.iter().map(|row| row[0].clone()).collect()
}

#[test]
fn should_search_a_joined_column_with_its_index_options() {
    for (options, bodies, text, expected) in CASES {
        // Arrange
        let (cassie, session) = fixture(options, &bodies);
        let single = matches(&cassie, &session, "", "notes n", text);

        // Act
        let joined = matches(
            &cassie,
            &session,
            "",
            "notes n JOIN owners o ON o.id = n.owner",
            text,
        );

        // Assert
        let expected = expected
            .iter()
            .map(|id| Value::Int64(*id))
            .collect::<Vec<_>>();
        assert_eq!(ids(&single), expected, "single: {options}");
        assert_eq!(joined, single, "join: {options}");
    }
}

#[test]
fn should_search_a_view_column_with_its_index_options() {
    for (options, bodies, text, _) in CASES {
        // Arrange
        let (cassie, session) = fixture(options, &bodies);
        let single = matches(&cassie, &session, "", "notes n", text);

        // Act
        let view = matches(&cassie, &session, "", "note_view n", text);
        let joined_view = matches(
            &cassie,
            &session,
            "",
            "note_view n JOIN owners o ON o.id = n.owner",
            text,
        );
        let joined_cte = matches(
            &cassie,
            &session,
            "WITH recent AS (SELECT * FROM notes) ",
            "recent n JOIN owners o ON o.id = n.owner",
            text,
        );

        // Assert
        assert_eq!(view, single, "view: {options}");
        assert_eq!(joined_view, single, "joined view: {options}");
        assert_eq!(joined_cte, single, "joined CTE: {options}");
    }
}

#[test]
fn should_score_a_joined_column_against_its_own_table() {
    // Arrange
    let (cassie, session) = stemmed();
    run(&cassie, &session, "CREATE TABLE tags (note INT, tag TEXT)");
    run(
        &cassie,
        &session,
        "INSERT INTO tags (note, tag) VALUES (1, 'a'), (1, 'b'), (1, 'c'), (2, 'a'), (3, 'a')",
    );
    let single = run(
        &cassie,
        &session,
        "SELECT id, search_score(body, 'run') FROM notes ORDER BY id",
    );

    // Act
    let joined = run(
        &cassie,
        &session,
        "SELECT n.id, search_score(n.body, 'run') FROM notes n JOIN tags t ON t.note = n.id \
         ORDER BY n.id, t.tag",
    );

    // Assert
    let repeated = [0, 0, 0, 1, 2].map(|position| single[position].clone());
    assert_eq!(joined, repeated);
}

#[test]
fn should_give_each_joined_table_its_own_index_options() {
    // Arrange
    let (cassie, session) = fixture("stemming = 'english'", &["running shoes", "walking"]);
    table(
        &cassie,
        &session,
        "memos",
        "stemming = 'none'",
        &["running late", "run now"],
    );
    let scores = |name: &str| {
        run(
            &cassie,
            &session,
            &format!(
                "SELECT search_score(body, 'run'), snippet(body, 'run') FROM {name} ORDER BY id"
            ),
        )
    };
    let (notes, memos) = (scores("notes"), scores("memos"));

    // Act
    let joined = run(
        &cassie,
        &session,
        "SELECT search_score(n.body, 'run'), snippet(n.body, 'run'), \
         search_score(m.body, 'run'), snippet(m.body, 'run') \
         FROM notes n JOIN memos m ON m.id = n.id ORDER BY n.id",
    );

    // Assert
    assert_eq!(
        notes[0][1],
        Value::String("<mark>running</mark> shoes".to_string())
    );
    assert_eq!(memos[0][1], Value::String("running late".to_string()));
    for (position, row) in joined.iter().enumerate() {
        assert_eq!(row[..2], notes[position][..], "notes row {position}");
        assert_eq!(row[2..], memos[position][..], "memos row {position}");
    }
}

#[test]
fn should_search_a_join_condition_with_the_index_options() {
    // Arrange
    let (cassie, session) = stemmed();

    // Act
    let joined = run(
        &cassie,
        &session,
        "SELECT o.id, n.id FROM owners o JOIN notes n \
         ON n.owner = o.id AND search(n.body, 'run') ORDER BY o.id, n.id",
    );

    // Assert
    assert_eq!(
        joined,
        [1, 3].map(|note| vec![Value::Int64(1), Value::Int64(note)])
    );
}

#[test]
fn should_expand_a_joined_prefix_against_its_own_table() {
    // Arrange
    let (cassie, session) = stemmed();
    let statement = |source: &str| {
        format!("SELECT snippet(n.body, 'sho*', 'query') FROM {source} ORDER BY n.id")
    };
    let single = run(&cassie, &session, &statement("notes n"));

    // Act
    let joined = run(
        &cassie,
        &session,
        &statement("notes n JOIN owners o ON o.id = n.owner"),
    );

    // Assert
    assert_eq!(
        single[0][0],
        Value::String("running <mark>shoes</mark>".to_string())
    );
    assert_eq!(joined, single);
}

#[test]
fn should_count_matches_with_the_index_options() {
    // Arrange
    let (cassie, session) = stemmed();
    let cases = [
        (
            "SELECT count(*) FROM notes WHERE search(body, 'run')",
            vec![vec![Value::Int64(2)]],
        ),
        (
            "SELECT owner, count(*) FROM notes WHERE search(body, 'run') GROUP BY owner",
            vec![vec![Value::Int64(1), Value::Int64(2)]],
        ),
        (
            "SELECT count(*) FROM notes n JOIN owners o ON o.id = n.owner \
             WHERE search(n.body, 'run')",
            vec![vec![Value::Int64(2)]],
        ),
        (
            "SELECT o.id FROM owners o WHERE EXISTS (SELECT 1 FROM notes n \
             WHERE n.id = o.id AND search(n.body, 'run')) ORDER BY o.id",
            vec![vec![Value::Int64(1)]],
        ),
    ];

    for (sql, expected) in cases {
        // Act
        let actual = run(&cassie, &session, sql);

        // Assert
        assert_eq!(actual, expected, "{sql}");
    }
}

/// Forty rows that each look for a word in the group they name, and the same
/// few bodies in a table with a stemming index and one without.
fn seed_wanted_words(cassie: &Cassie, session: &CassieSession) {
    run(
        cassie,
        session,
        "CREATE TABLE wanted (id INT, grp INT, word TEXT)",
    );
    run(
        cassie,
        session,
        "INSERT INTO wanted SELECT n, n % 5, \
         CASE n % 3 WHEN 0 THEN 'run' WHEN 1 THEN 'apple' ELSE 'running' END \
         FROM generate_series(1, 40) AS s(n)",
    );
    for name in ["stemmed_words", "plain_words"] {
        run(
            cassie,
            session,
            &format!("CREATE TABLE {name} (id INT, grp INT, body TEXT)"),
        );
        run(
            cassie,
            session,
            &format!(
                "INSERT INTO {name} VALUES (1, 1, 'running shoes'), (2, 2, 'runs fast'), \
                 (3, 3, 'apple pie'), (4, 4, 'walking'), (5, 0, 'run'), (6, 1, 'apples')"
            ),
        );
    }
    run(
        cassie,
        session,
        "CREATE INDEX stemmed_words_body ON stemmed_words USING fulltext (body) \
         WITH (stemming = 'english')",
    );
}

fn collection_scans(cassie: &Cassie) -> u64 {
    cassie.metrics()["read_paths"]["collection_scans"]
        .as_u64()
        .expect("scan counter")
}

#[test]
fn should_read_the_table_of_a_search_for_an_outer_word_once() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed_wanted_words(&cassie, &session);
    let mut answers = Vec::new();

    for table in ["stemmed_words", "plain_words"] {
        let joined = run(
            &cassie,
            &session,
            &format!(
                "SELECT DISTINCT w.id FROM wanted w JOIN {table} d ON d.grp = w.grp \
                 WHERE search(d.body, w.word) ORDER BY w.id"
            ),
        );
        let before = collection_scans(&cassie);

        // Act
        let existing = run(
            &cassie,
            &session,
            &format!(
                "SELECT w.id FROM wanted w WHERE EXISTS (SELECT 1 FROM {table} d \
                 WHERE d.grp = w.grp AND search(d.body, w.word)) ORDER BY w.id"
            ),
        );

        // Assert
        let scans = collection_scans(&cassie) - before;
        assert!(scans <= 4, "{table}: {scans} scans");
        assert!(!joined.is_empty(), "{table}");
        assert_eq!(existing, joined, "{table}");
        answers.push(existing);
    }
    assert_ne!(
        answers[0], answers[1],
        "the index settings change the answer"
    );
}

/// Holds the counted words of one table of `wide_words`, but not of two.
const ONE_VOCABULARY: usize = 256 * 1024;

/// A table of 20 texts with 100 words each that no other text has.
fn wide_words(cassie: &Cassie, session: &CassieSession, name: &str) {
    let bodies = (0..20)
        .map(|row| {
            (0..100)
                .map(|word| format!("w{}", row * 100 + word))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>();
    let bodies = bodies.iter().map(String::as_str).collect::<Vec<_>>();
    table(cassie, session, name, "analyzer = 'simple'", &bodies);
}

fn within_one_vocabulary(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
) -> Result<usize, CassieError> {
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: ONE_VOCABULARY,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    cassie
        .execute_sql_with_controls(session, sql, vec![], ExecutionMode::SimpleQuery, &controls)
        .map(|result| result.rows().len())
}

#[test]
fn should_count_the_statistics_of_every_joined_table_against_the_budget() {
    // Arrange
    let cassie = support::new_in_memory_cassie().expect("cassie");
    let session = cassie.create_session("tester", None);
    wide_words(&cassie, &session, "wide_a");
    wide_words(&cassie, &session, "wide_b");
    let source = "FROM wide_a a JOIN wide_b b ON b.id = a.id";

    // Act
    let one = within_one_vocabulary(
        &cassie,
        &session,
        &format!("SELECT a.id, search_score(a.body, 'w1') {source}"),
    );
    let both = within_one_vocabulary(
        &cassie,
        &session,
        &format!("SELECT search_score(a.body, 'w1'), search_score(b.body, 'w1') {source}"),
    );

    // Assert
    assert!(matches!(one, Ok(20)), "one table: {one:?}");
    assert!(
        matches!(both, Err(CassieError::ResourceLimit(_))),
        "both tables: {both:?}"
    );
}
