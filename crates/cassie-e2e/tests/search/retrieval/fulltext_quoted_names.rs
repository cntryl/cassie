//! A search of a column whose name needs quotes, for its capitals or a dot,
//! scores as the search of a column with a plain name and the same texts.

use super::support_sql as support;

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

/// The names that a statement uses for the same tables, aliases and columns.
/// `{one}` and `{two}` differ only by case in the quoted table.
const PLAIN: [(&str, &str); 8] = [
    ("{docs}", "docs"),
    ("{d}", "d"),
    ("{one}", "one"),
    ("{two}", "two"),
    ("{three}", "three"),
    ("{kinds}", "kinds"),
    ("{k}", "k"),
    ("{label}", "label"),
];
const QUOTED: [(&str, &str); 8] = [
    ("{docs}", "\"My.Docs\""),
    ("{d}", "\"D.x\""),
    ("{one}", "\"Body\""),
    ("{two}", "body"),
    ("{three}", "\"a.b\""),
    ("{kinds}", "\"Kinds\""),
    ("{k}", "\"K\""),
    ("{label}", "\"Label\""),
];
const JOIN: &str = "FROM {docs} {d} JOIN {kinds} {k} ON {d}.kind = {k}.id";

fn named(names: &[(&str, &str)], statement: &str) -> String {
    names.iter().fold(
        statement.replace("{join}", JOIN),
        |statement, (slot, name)| statement.replace(slot, name),
    )
}

fn run(cassie: &Cassie, session: &CassieSession, statement: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, statement, vec![])
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows()
        .to_vec()
}

/// The same rows under plain and under quoted names. Only a stemmed search
/// finds `run` in the text `running dogs` and in the label `run runs`.
fn fixture() -> (Cassie, CassieSession) {
    let cassie = support::new_in_memory_cassie().expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for names in [&PLAIN, &QUOTED] {
        for statement in [
            "CREATE TABLE {docs} (id INT, kind INT, {one} TEXT, {two} TEXT, {three} TEXT)",
            "INSERT INTO {docs} VALUES (1, 1, 'amber amber', 'violet', 'red'), \
             (2, 1, 'violet', 'violet amber', 'amber amber red'), \
             (3, 2, 'amber red', 'violet', 'blue'), (4, 2, 'running dogs', 'blue', 'blue')",
            "CREATE TABLE {kinds} (id INT, {label} TEXT)",
            "INSERT INTO {kinds} VALUES (1, 'run runs'), (2, 'other')",
        ] {
            run(&cassie, &session, &named(names, statement));
        }
    }
    for statement in [
        "CREATE INDEX docs_one ON docs USING fulltext (one) WITH (stemming = 'english')",
        "CREATE INDEX quoted_one ON \"My.Docs\" USING fulltext (\"Body\") WITH (stemming = 'english')",
        "CREATE INDEX kinds_label ON kinds USING fulltext (label) WITH (stemming = 'english')",
        "CREATE INDEX quoted_label ON \"Kinds\" USING fulltext (\"Label\") WITH (stemming = 'english')",
    ] {
        run(&cassie, &session, statement);
    }
    (cassie, session)
}

fn has_score(rows: &[Vec<Value>]) -> bool {
    let positive = |value: &Value| matches!(value, Value::Float64(score) if *score > 0.0);
    rows.iter().flatten().any(positive)
}

/// The rows of each statement under `names`.
fn answers(
    (cassie, session): &(Cassie, CassieSession),
    names: &[(&str, &str)],
    statements: &[&str],
) -> Vec<Vec<Vec<Value>>> {
    statements
        .iter()
        .map(|statement| run(cassie, session, &named(names, statement)))
        .collect()
}

fn assert_same_scores(
    statements: &[&str],
    actual: &[Vec<Vec<Value>>],
    expected: &[Vec<Vec<Value>>],
) {
    for ((statement, actual), expected) in statements.iter().zip(actual).zip(expected) {
        assert!(has_score(expected), "{statement}: {expected:?}");
        assert_eq!(actual, expected, "{statement}");
    }
}

#[test]
fn should_score_joined_columns_whose_names_need_quotes() {
    // Arrange
    let fixture = fixture();
    let statements = [
        "SELECT {d}.id, search_score({one}, 'amber') {join} WHERE search({one}, 'amber') ORDER BY 1",
        "SELECT {d}.id, search_score({d}.{one}, 'amber') {join} ORDER BY 1",
        "SELECT {d}.id, search_score({d}.{two}, 'amber') {join} ORDER BY 1",
        "SELECT {d}.id, search_score({d}.{three}, 'amber') {join} ORDER BY 1",
        "SELECT {d}.id, search_score({d}.{one}, 'amber'), search_score({d}.{two}, 'amber'), \
         search_score({k}.{label}, 'running') {join} ORDER BY 1",
        "SELECT {docs}.id, search_score({docs}.{one}, 'run') FROM {docs} \
         JOIN {kinds} ON {docs}.kind = {kinds}.id WHERE search({docs}.{one}, 'run')",
    ];
    let expected = answers(&fixture, &PLAIN, &statements);

    // Act
    let actual = answers(&fixture, &QUOTED, &statements);

    // Assert
    assert_same_scores(&statements, &actual, &expected);
}

#[test]
fn should_aggregate_the_scores_of_joined_columns_whose_names_need_quotes() {
    // Arrange
    let fixture = fixture();
    let statements = [
        "SELECT count(*), sum(search_score({d}.{one}, 'amber')) {join}",
        "SELECT count(*), max(search_score({d}.{one}, 'run')) {join} WHERE search({d}.{one}, 'run')",
        "SELECT {d}.kind, sum(search_score({d}.{one}, 'amber')) {join} GROUP BY {d}.kind ORDER BY 1",
        "SELECT sum(search_score({one}, 'amber')) FROM {docs}",
        "SELECT sum(search_score({three}, 'amber')) FROM {docs}",
    ];
    let expected = answers(&fixture, &PLAIN, &statements);

    // Act
    let actual = answers(&fixture, &QUOTED, &statements);

    // Assert
    assert_same_scores(&statements, &actual, &expected);
}

#[test]
fn should_select_rows_by_the_score_of_a_joined_column_whose_name_needs_quotes() {
    // Arrange
    let (cassie, session) = fixture();
    let ids = |ids: &[i64]| {
        ids.iter()
            .map(|id| vec![Value::Int64(*id)])
            .collect::<Vec<_>>()
    };
    let on_score = "SELECT {d}.id FROM {docs} {d} JOIN {kinds} {k} ON {d}.kind = {k}.id \
                    AND search_score({d}.{one}, 'amber') > 0 ORDER BY 1";
    let in_subquery = "SELECT id FROM {docs} WHERE id IN (SELECT {d}.id {join} \
                       WHERE search_score({d}.{one}, 'amber') > 0) ORDER BY 1";
    let prefix = "SELECT {d}.id {join} WHERE search({d}.{one}, 'amb*', 'query') \
                  AND snippet({d}.{one}, 'amb*', 'query') LIKE '%<mark>amber</mark>%' ORDER BY 1";

    // Act
    let rows = [on_score, in_subquery, prefix]
        .map(|statement| run(&cassie, &session, &named(&QUOTED, statement)));

    // Assert
    assert_eq!(rows, [ids(&[1, 3]), ids(&[1, 3]), ids(&[1, 3])]);
}

#[test]
fn should_write_rows_by_the_score_of_a_column_whose_name_needs_quotes() {
    // Arrange
    let (cassie, session) = fixture();
    let statements = [
        "UPDATE {docs} SET kind = kind + 10 WHERE search_score({one}, 'amber') > 0",
        "UPDATE {docs} d SET kind = d.kind + 20 FROM {kinds} k \
         WHERE k.id = 1 AND search_score(d.{one}, 'run') > 0",
        "DELETE FROM {docs} WHERE search_score({three}, 'amber') > 0",
    ];

    // Act
    for statement in statements {
        run(&cassie, &session, &named(&QUOTED, statement));
    }
    let rows = run(
        &cassie,
        &session,
        "SELECT id, kind FROM \"My.Docs\" ORDER BY id",
    );

    // Assert
    let row = |id, kind| vec![Value::Int64(id), Value::Int64(kind)];
    assert_eq!(rows, [row(1, 11), row(3, 12), row(4, 22)]);
}

#[test]
fn should_count_the_own_rows_of_a_transaction_in_the_scores_of_quoted_names() {
    // Arrange
    let (cassie, session) = fixture();
    let scores = "SELECT {d}.id, search_score({d}.{one}, 'amber') {join} ORDER BY 1";
    run(&cassie, &session, "BEGIN");
    for names in [&PLAIN, &QUOTED] {
        let insert = "INSERT INTO {docs} VALUES (5, 1, 'amber dogs', 'violet', 'red')";
        run(&cassie, &session, &named(names, insert));
    }

    // Act
    let plain = run(&cassie, &session, &named(&PLAIN, scores));
    let quoted = run(&cassie, &session, &named(&QUOTED, scores));
    run(&cassie, &session, "ROLLBACK");

    // Assert
    assert_eq!(plain.len(), 5);
    assert!(has_score(&plain[4..]), "{plain:?}");
    assert_eq!(quoted, plain);
}

/// The declared id and the score of each row that a ranked search of `_id` and
/// a score returns.
fn ranked(
    fixture: &(Cassie, CassieSession),
    names: &[(&str, &str)],
    statement: &str,
) -> Vec<Vec<Value>> {
    let (cassie, session) = fixture;
    let declared = run(cassie, session, &named(names, "SELECT _id, id FROM {docs}"));
    run(cassie, session, &named(names, statement))
        .into_iter()
        .map(|row| {
            let id = declared.iter().find(|known| known[0] == row[0]);
            vec![id.expect("a stored row")[1].clone(), row[1].clone()]
        })
        .collect()
}

/// Refs #2910
#[test]
fn should_rank_a_quoted_column_like_a_plain_one_without_its_index() {
    // Arrange
    let fixture = fixture();
    let (cassie, session) = &fixture;
    for statement in ["DROP INDEX docs_one", "DROP INDEX quoted_one"] {
        run(cassie, session, statement);
    }
    let statements = [
        "SELECT _id, search_score({one}, 'amber') AS s FROM {docs} \
         WHERE search({one}, 'amber') ORDER BY s DESC LIMIT 5",
        "SELECT _id, search_score({three}, 'amber') AS s FROM {docs} \
         WHERE search({three}, 'amber') ORDER BY s DESC LIMIT 5",
        "SELECT _id, search_score({one}, 'amber') AS s FROM {docs} ORDER BY s DESC LIMIT 2",
    ];

    // Act
    let rank = |names: &[(&str, &str)]| {
        statements
            .iter()
            .map(|statement| ranked(&fixture, names, statement))
            .collect::<Vec<_>>()
    };
    let plain = rank(&PLAIN);
    let quoted = rank(&QUOTED);

    // Assert
    assert_eq!(plain.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1, 2]);
    assert_same_scores(&statements, &quoted, &plain);
}

/// Refs #2910
#[test]
fn should_rank_the_own_rows_of_a_transaction_by_a_quoted_column() {
    // Arrange
    let fixture = fixture();
    let (cassie, session) = &fixture;
    let statement = "SELECT _id, search_score({one}, 'amber') AS s FROM {docs} \
                     WHERE search({one}, 'amber') ORDER BY s DESC LIMIT 5";
    run(cassie, session, "BEGIN");
    for names in [&PLAIN, &QUOTED] {
        let insert = "INSERT INTO {docs} VALUES (5, 1, 'amber amber amber', 'blue', 'red')";
        run(cassie, session, &named(names, insert));
    }

    // Act
    let plain = ranked(&fixture, &PLAIN, statement);
    let quoted = ranked(&fixture, &QUOTED, statement);
    run(cassie, session, "ROLLBACK");

    // Assert
    assert_eq!(plain.len(), 3, "{plain:?}");
    assert_same_scores(&[statement], &[quoted], &[plain]);
}
