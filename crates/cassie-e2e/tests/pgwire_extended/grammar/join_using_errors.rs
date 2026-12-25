//! JOIN USING row and descriptor oracles from PostgreSQL 18.7.

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;

const SETUP: &[&str] = &[
    "CREATE TABLE owners (id INT PRIMARY KEY, name TEXT)",
    "CREATE TABLE items (id INT PRIMARY KEY, owner_id INT)",
    "INSERT INTO owners VALUES (1, 'one'), (2, 'two')",
    "INSERT INTO items VALUES (10, 1), (11, 1), (12, NULL), (13, 9)",
    // These declared ids correspond to `position` in the PostgreSQL oracle.
    "CREATE TABLE ln (id INT, a SMALLINT, b TEXT, l TEXT)",
    "CREATE TABLE rn (id BIGINT, a INT, b TEXT, r TEXT)",
    "INSERT INTO ln VALUES (1, 1, 'a', 'match'), (2, 2, 'a', 'absent'), (3, NULL, 'a', 'null')",
    "INSERT INTO rn VALUES (4, 1, 'a', 'first'), (5, 1, 'a', 'second'), (6, NULL, 'a', 'null')",
];

fn statement(sql: &str) -> Step {
    Step::ThroughReady(vec![wire::simple_query_frame(sql)])
}

fn columns(frames: &[(u8, Vec<u8>)]) -> Vec<(String, i32)> {
    let description = frames
        .iter()
        .find(|frame| frame.0 == b'T')
        .expect("RowDescription");
    wire::parse_row_description(&description.1)
        .into_iter()
        .map(|column| (column.name, column.type_oid))
        .collect()
}

fn expected_columns(cols: &[(&str, i32)]) -> Vec<(String, i32)> {
    cols.iter()
        .map(|(name, oid)| ((*name).to_owned(), *oid))
        .collect()
}

fn assert_rows<const WIDTH: usize>(frames: &[(u8, Vec<u8>)], expected: &[[Option<&str>; WIDTH]]) {
    assert_eq!(wire::error_code(frames), None);
    let expected = expected
        .iter()
        .map(|row| row.iter().map(|item| item.map(str::to_owned)).collect())
        .collect::<Vec<Vec<Option<String>>>>();
    assert_eq!(wire::data_rows(frames), expected);
}

#[test]
fn should_merge_the_shared_key_given_base_or_derived_join_inputs() {
    // Arrange
    let queries = [
        "SELECT * FROM items INNER JOIN (SELECT id AS owner_id, name FROM owners) o          USING (owner_id) ORDER BY items.id",
        "SELECT * FROM items LEFT JOIN owners o(owner_id, name) USING(owner_id)          ORDER BY items.id",
        "SELECT items.owner_id, o.owner_id, owner_id FROM items          LEFT JOIN (SELECT id AS owner_id, name FROM owners) o          USING (owner_id) ORDER BY items.id",
        "SELECT items.id, o.name FROM items JOIN (SELECT id AS owner_id, name FROM owners) o          ON items.owner_id = o.owner_id ORDER BY items.id",
    ];

    // Act
    let batches = run_script(
        "join-using-single",
        SETUP
            .iter()
            .map(|sql| statement(sql))
            .chain(queries.into_iter().map(statement))
            .collect(),
    );

    // Assert
    assert!(batches[..SETUP.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    let [inner, left, qualified, on] = &batches[SETUP.len()..] else {
        panic!("expected four query results");
    };
    let merged = expected_columns(&[("owner_id", 23), ("id", 23), ("name", 25)]);
    assert_eq!(columns(inner), merged);
    assert_eq!(columns(left), merged);
    let expected = [
        [Some("1"), Some("10"), Some("one")],
        [Some("1"), Some("11"), Some("one")],
        [None, Some("12"), None],
        [Some("9"), Some("13"), None],
    ];
    assert_rows(inner, &expected[..2]);
    assert_rows(left, &expected);
    assert_eq!(columns(qualified), expected_columns(&[("owner_id", 23); 3]));
    assert_rows(
        qualified,
        &[
            [Some("1"), Some("1"), Some("1")],
            [Some("1"), Some("1"), Some("1")],
            [None, None, None],
            [Some("9"), None, Some("9")],
        ],
    );
    assert_eq!(columns(on), expected_columns(&[("id", 23), ("name", 25)]));
    assert_rows(on, &[[Some("10"), Some("one")], [Some("11"), Some("one")]]);
}

#[test]
fn should_describe_composite_using_keys_given_qualified_wildcards() {
    // Arrange
    let inner = "SELECT * FROM ln INNER JOIN rn USING (b, a) ORDER BY ln.id,rn.id";
    let left = "SELECT a,b,ln.*,rn.* FROM ln LEFT JOIN rn USING (b,a)                 ORDER BY ln.id,rn.id";
    let steps = SETUP
        .iter()
        .map(|sql| statement(sql))
        .chain([
            statement(inner),
            Step::ThroughReady(vec![
                wire::parse_frame("composite_using", left),
                wire::describe_statement_frame("composite_using"),
                wire::sync_frame(),
            ]),
            Step::ThroughReady(vec![
                wire::bind_frame("joined", "composite_using", &[]),
                wire::describe_portal_frame("joined"),
                wire::execute_frame("joined"),
                wire::sync_frame(),
            ]),
        ])
        .collect();

    // Act
    let batches = run_script("join-using-composite", steps);

    // Assert
    assert_composite_using_results(&batches);
}

fn assert_composite_using_results(batches: &[Vec<(u8, Vec<u8>)>]) {
    assert!(batches[..SETUP.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    let [inner, described, left] = &batches[SETUP.len()..] else {
        panic!("expected composite query, statement description, and portal");
    };
    assert_eq!(
        columns(inner),
        expected_columns(&[
            ("b", 25),
            ("a", 23),
            ("id", 23),
            ("l", 25),
            ("id", 20),
            ("r", 25),
        ])
    );
    assert_rows(
        inner,
        &[
            [
                Some("a"),
                Some("1"),
                Some("1"),
                Some("match"),
                Some("4"),
                Some("first"),
            ],
            [
                Some("a"),
                Some("1"),
                Some("1"),
                Some("match"),
                Some("5"),
                Some("second"),
            ],
        ],
    );
    let qualified = expected_columns(&[
        ("a", 23),
        ("b", 25),
        ("id", 23),
        ("a", 21),
        ("b", 25),
        ("l", 25),
        ("id", 20),
        ("a", 23),
        ("b", 25),
        ("r", 25),
    ]);
    assert_eq!(wire::error_code(described), None);
    assert_eq!(columns(described), qualified);
    assert_eq!(columns(left), qualified);
    assert_composite_left_rows(left);
}

fn assert_composite_left_rows(left: &[(u8, Vec<u8>)]) {
    assert_rows(
        left,
        &[
            [
                Some("1"),
                Some("a"),
                Some("1"),
                Some("1"),
                Some("a"),
                Some("match"),
                Some("4"),
                Some("1"),
                Some("a"),
                Some("first"),
            ],
            [
                Some("1"),
                Some("a"),
                Some("1"),
                Some("1"),
                Some("a"),
                Some("match"),
                Some("5"),
                Some("1"),
                Some("a"),
                Some("second"),
            ],
            [
                Some("2"),
                Some("a"),
                Some("2"),
                Some("2"),
                Some("a"),
                Some("absent"),
                None,
                None,
                None,
                None,
            ],
            [
                None,
                Some("a"),
                Some("3"),
                None,
                Some("a"),
                Some("null"),
                None,
                None,
                None,
                None,
            ],
        ],
    );
}

#[test]
fn should_reject_an_invalid_using_key_list() {
    // Arrange
    let queries = [
        ("SELECT * FROM ln JOIN rn USING ()", "42601"),
        ("SELECT * FROM ln JOIN rn USING (a,)", "42601"),
        ("SELECT * FROM ln JOIN rn USING (ln.a)", "42601"),
        ("SELECT * FROM ln JOIN rn USING (a + b)", "42601"),
        ("SELECT * FROM ln JOIN rn USING (1)", "42601"),
        ("SELECT * FROM ln JOIN rn USING (a, a)", "42701"),
        ("SELECT * FROM ln JOIN rn USING (missing)", "42703"),
        ("SELECT * FROM ln JOIN rn USING (r)", "42703"),
        (
            "SELECT * FROM (SELECT a,a FROM ln) l JOIN rn USING (a)",
            "42702",
        ),
    ];

    // Act
    let batches = run_script(
        "join-using-errors",
        SETUP
            .iter()
            .map(|sql| statement(sql))
            .chain(queries.iter().map(|(sql, _)| statement(sql)))
            .collect(),
    );

    // Assert
    assert!(batches[..SETUP.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    for ((sql, state), frames) in queries.into_iter().zip(&batches[SETUP.len()..]) {
        assert_eq!(wire::error_code(frames).as_deref(), Some(state), "{sql}");
        assert!(wire::data_rows(frames).is_empty(), "{sql}");
        assert!(!frames.iter().any(|frame| frame.0 == b'T'), "{sql}");
    }
}

const CHARACTER_KEYS: &[&str] = &[
    "CREATE TABLE v (id INT, k VARCHAR(10))",
    "CREATE TABLE t (id INT, k TEXT)",
    "CREATE TABLE b (id INT, k CHAR(10))",
    "INSERT INTO v VALUES (1, 'one')",
    "INSERT INTO t VALUES (2, 'one')",
    "INSERT INTO b VALUES (3, 'one')",
];

#[test]
fn should_use_the_left_character_type_given_mutually_coercible_using_keys() {
    // Arrange
    let scenarios = [
        ("SELECT k FROM v JOIN t USING (k)", 1043, "one"),
        ("SELECT k FROM t JOIN v USING (k)", 25, "one"),
        ("SELECT k FROM b JOIN t USING (k)", 1042, "one       "),
        ("SELECT k FROM t JOIN b USING (k)", 25, "one"),
        ("SELECT k FROM b JOIN v USING (k)", 1042, "one       "),
        ("SELECT k FROM v JOIN b USING (k)", 1043, "one"),
    ];
    let steps = CHARACTER_KEYS
        .iter()
        .map(|sql| statement(sql))
        .chain(scenarios.iter().map(|(sql, _, _)| statement(sql)))
        .collect();

    // Act
    let batches = run_script("join-using-character-types", steps);

    // Assert
    assert!(batches[..CHARACTER_KEYS.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    for ((sql, oid, value), frames) in scenarios.into_iter().zip(&batches[CHARACTER_KEYS.len()..]) {
        assert_eq!(wire::error_code(frames), None, "{sql}");
        let description = frames
            .iter()
            .find(|frame| frame.0 == b'T')
            .expect("RowDescription");
        let result = wire::parse_row_description(&description.1);
        assert_eq!(result.len(), 1, "{sql}");
        assert_eq!(
            (
                result[0].name.as_str(),
                result[0].type_oid,
                result[0].type_mod
            ),
            ("k", oid, -1),
            "{sql}"
        );
        assert_rows(frames, &[[Some(value)]]);
    }
}

#[test]
fn should_preserve_merged_character_padding_in_join_projections() {
    // Arrange
    let sql = "SELECT *, b.*, t.k FROM b LEFT JOIN t USING (k)";
    let steps = CHARACTER_KEYS
        .iter()
        .map(|sql| statement(sql))
        .chain([statement(sql)])
        .collect();

    // Act
    let batches = run_script("join-using-character-padding", steps);

    // Assert
    assert!(batches[..CHARACTER_KEYS.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    let result = &batches[CHARACTER_KEYS.len()];
    assert_eq!(
        columns(result),
        expected_columns(&[
            ("k", 1042),
            ("id", 23),
            ("id", 23),
            ("id", 23),
            ("k", 1042),
            ("k", 25)
        ])
    );
    assert_rows(
        result,
        &[[
            Some("one       "),
            Some("3"),
            Some("2"),
            Some("3"),
            Some("one       "),
            Some("one"),
        ]],
    );
}

#[test]
fn should_describe_a_qualified_key_from_its_join_input() {
    // Arrange
    let queries = [
        "SELECT t.k AS explicit_right FROM b LEFT JOIN t USING (k)",
        "SELECT t.k AS explicit_right FROM b LEFT JOIN t ON b.k = t.k",
    ];
    let steps = CHARACTER_KEYS
        .iter()
        .map(|sql| statement(sql))
        .chain(queries.into_iter().map(statement))
        .collect();

    // Act
    let batches = run_script("join-qualified-key-descriptor", steps);

    // Assert
    assert!(batches[..CHARACTER_KEYS.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    for result in &batches[CHARACTER_KEYS.len()..] {
        let description = result
            .iter()
            .find(|frame| frame.0 == b'T')
            .expect("RowDescription");
        let fields = wire::parse_row_description(&description.1);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "explicit_right");
        assert_eq!((fields[0].type_oid, fields[0].type_mod), (25, -1));
        assert_rows(result, &[[Some("one")]]);
    }
}

#[test]
fn should_bind_a_merged_using_key_in_an_inner_query() {
    // Arrange
    let scalar = "SELECT k, (SELECT k), (SELECT k FROM (SELECT 'inner' AS k) i)                   FROM v LEFT JOIN t USING (k)";
    let lateral = "SELECT k, x.merged FROM v LEFT JOIN t USING (k)                    CROSS JOIN LATERAL (SELECT k AS merged) x";
    let steps = CHARACTER_KEYS
        .iter()
        .map(|sql| statement(sql))
        .chain([statement(scalar), statement(lateral)])
        .collect();

    // Act
    let batches = run_script("join-using-correlated-keys", steps);

    // Assert
    assert!(batches[..CHARACTER_KEYS.len()]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    let [scalar, lateral] = &batches[CHARACTER_KEYS.len()..] else {
        panic!("expected two correlated query results");
    };
    assert_rows(scalar, &[[Some("one"), Some("one"), Some("inner")]]);
    assert_eq!(
        columns(scalar),
        expected_columns(&[("k", 1043), ("k", 1043), ("k", 25)])
    );
    assert_rows(lateral, &[[Some("one"), Some("one")]]);
    assert_eq!(
        columns(lateral),
        expected_columns(&[("k", 1043), ("merged", 1043)])
    );
}
