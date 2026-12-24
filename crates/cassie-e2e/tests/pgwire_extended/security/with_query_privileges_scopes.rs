//! A role reads through a `WITH` name at any depth of a write only what the
//! query reads, whether or not a table has the name (#2130). The rows are those
//! PostgreSQL 18.6 returns.

use super::{outcomes, refused, Rows};

/// A table the role may not read, and a name no table has.
const NAMES: [&str; 2] = ["hidden", "s"];

macro_rules! outer {
    () => {
        "WITH {q} AS (SELECT id, v FROM source) "
    };
}

/// An inner query of the same name that reads the outer one.
macro_rules! same_name {
    () => {
        "(WITH {q} AS (SELECT * FROM {q}) SELECT max(v) FROM {q})"
    };
}

macro_rules! merge {
    () => {
        "MERGE INTO held USING source ON source.id = held.id "
    };
}

/// Statements whose inner `WITH` list hides a name that it reads.
const HIDDEN_BY_AN_INNER_LIST: [&str; 15] = [
    concat!(
        outer!(),
        "UPDATE held SET v = ",
        same_name!(),
        " WHERE id = 1 RETURNING v"
    ),
    concat!(
        outer!(),
        "DELETE FROM held WHERE id = 1 AND ",
        same_name!(),
        " < 0"
    ),
    concat!(outer!(), "INSERT INTO log VALUES (7, ", same_name!(), ")"),
    concat!(
        outer!(),
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = ",
        same_name!()
    ),
    concat!(
        outer!(),
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = 5 WHERE ",
        same_name!(),
        " < 0"
    ),
    concat!(
        outer!(),
        "UPDATE held SET (v) = ",
        same_name!(),
        " WHERE id = 1"
    ),
    concat!(
        outer!(),
        "UPDATE held SET v = 5 WHERE ",
        same_name!(),
        " < 0"
    ),
    concat!(
        outer!(),
        "INSERT INTO log VALUES (8, 1) RETURNING ",
        same_name!()
    ),
    concat!(
        outer!(),
        merge!(),
        "AND ",
        same_name!(),
        " < 0 WHEN MATCHED THEN UPDATE SET v = 0"
    ),
    concat!(
        outer!(),
        merge!(),
        "WHEN MATCHED AND ",
        same_name!(),
        " < 0 THEN DELETE"
    ),
    concat!(
        outer!(),
        merge!(),
        "WHEN MATCHED THEN UPDATE SET v = ",
        same_name!()
    ),
    concat!(
        outer!(),
        merge!(),
        "WHEN NOT MATCHED THEN INSERT VALUES (source.id, ",
        same_name!(),
        ")"
    ),
    "WITH {q} AS (SELECT id, v FROM source), u AS (UPDATE held SET v = \
     (WITH {q} AS (SELECT * FROM {q}) SELECT max(v) FROM {q}) WHERE id = 1 RETURNING v) \
     SELECT * FROM u",
    "WITH {q} AS (SELECT id, v FROM source), b AS (SELECT id, v FROM {q}) UPDATE held \
     SET v = (WITH {q} AS (SELECT 5 AS v) SELECT max(v) FROM b) WHERE id = 1",
    concat!(
        outer!(),
        "UPDATE held SET v = (WITH i AS (SELECT * FROM {q}), {q} AS (SELECT * FROM i) ",
        "SELECT max(v) FROM {q}) WHERE id = 1"
    ),
];

/// Statements that read `source` under the name, with their rows.
const READS_SOURCE: [(&str, &[&[&str]]); 7] = [
    (
        "WITH u AS (WITH {q} AS (SELECT id, v FROM source) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT max(v) FROM {q}) RETURNING id, v) \
         SELECT id, v FROM u",
        &[&["1", "300"]],
    ),
    (
        "WITH u AS (WITH {q} AS (SELECT id, v FROM source) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = 5 WHERE EXISTS \
         (SELECT 1 FROM {q} WHERE {q}.v = 300) RETURNING id, v) SELECT id, v FROM u",
        &[&["1", "5"]],
    ),
    (
        concat!(
            "WITH u AS (WITH {q} AS (SELECT id, v FROM source) ",
            merge!(),
            "WHEN MATCHED THEN UPDATE SET v = (SELECT max({q}.v) FROM {q}) ",
            "RETURNING held.id, held.v) SELECT id, v FROM u"
        ),
        &[&["1", "300"]],
    ),
    (
        "WITH {q} AS (SELECT id, v FROM source), \
         u AS (INSERT INTO held SELECT id + 20, v FROM {q} RETURNING id, v) \
         INSERT INTO log SELECT id + 20, v FROM u RETURNING id",
        &[&["41"], &["43"]],
    ),
    (
        "WITH {q} AS (SELECT id, v FROM source), u AS (UPDATE held SET v = {q}.v FROM {q} \
         WHERE {q}.id = held.id RETURNING held.id, held.v) \
         INSERT INTO log SELECT id + 20, v FROM u RETURNING id",
        &[&["21"]],
    ),
    (
        "WITH {q} AS (SELECT id FROM source WHERE v = 100), \
         u AS (DELETE FROM held WHERE id IN (SELECT id FROM {q}) RETURNING id, v) \
         INSERT INTO log SELECT id + 20, v FROM u RETURNING id",
        &[&["21"]],
    ),
    (
        concat!(
            outer!(),
            merge!(),
            "WHEN MATCHED THEN UPDATE SET v = (SELECT v FROM {q} WHERE id = 3) RETURNING held.v"
        ),
        &[&["300"]],
    ),
];

/// A query over `held` alone under the name, whose column is a scalar subquery.
const READS_HELD: &str = "WITH {q} AS (SELECT id, \
     (SELECT max(9 * id) FROM held x WHERE x.id = held.id) AS v FROM held) \
     INSERT INTO log VALUES (2, 2) ON CONFLICT (id) DO UPDATE \
     SET v = (SELECT count(*) FROM {q} WHERE v > '5') RETURNING v";

/// Reads of `hidden` beside and below `WITH` queries, which stay checked.
const READS_HIDDEN: [&str; 3] = [
    "WITH s AS (SELECT 1 AS v) UPDATE held \
     SET v = (WITH i AS (SELECT v FROM hidden) SELECT max(v) FROM i) WHERE id = 1",
    "WITH u AS (WITH s AS (SELECT v FROM source) UPDATE held \
     SET v = (SELECT max(v) FROM hidden) RETURNING v) SELECT * FROM u",
    "WITH hidden AS (SELECT 1 AS v) UPDATE held \
     SET v = (SELECT max(v) FROM public.hidden) WHERE id = 1",
];

fn named(statement: &str) -> [String; 2] {
    NAMES.map(|name| statement.replace("{q}", name))
}

fn answers(
    cases: &[(&str, &[&[&str]])],
    code: Option<&str>,
) -> Vec<(String, (Option<String>, Rows))> {
    cases
        .iter()
        .flat_map(|(statement, rows)| {
            let rows: Rows = if code.is_some() {
                Rows::new()
            } else {
                rows.iter()
                    .map(|row| row.iter().map(|value| Some((*value).to_owned())).collect())
                    .collect()
            };
            named(statement).map(|sql| (sql, (code.map(str::to_owned), rows.clone())))
        })
        .collect()
}

#[test]
fn should_read_no_table_through_a_with_name_that_an_inner_list_hides() {
    // Arrange
    let cases = HIDDEN_BY_AN_INNER_LIST.map(|statement| (statement, &[] as &[&[&str]]));
    let expected = answers(&cases, Some("0A000"));
    let statements: Vec<String> = HIDDEN_BY_AN_INNER_LIST
        .iter()
        .flat_map(|sql| named(sql))
        .collect();

    // Act
    let actual = outcomes(true, statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_read_the_with_query_for_a_role_at_every_depth() {
    // Arrange
    let expected = answers(&READS_SOURCE, None);
    let statements: Vec<String> = READS_SOURCE
        .iter()
        .flat_map(|(sql, _)| named(sql))
        .collect();

    // Act
    let actual = outcomes(true, statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_check_the_table_a_with_query_reads_at_every_depth() {
    // Arrange
    let expected = answers(&READS_SOURCE, Some("42501"));
    let statements: Vec<String> = READS_SOURCE
        .iter()
        .flat_map(|(sql, _)| named(sql))
        .collect();

    // Act
    let actual = outcomes(false, statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_need_only_the_tables_a_with_query_reads() {
    // Arrange
    let cases: [(&str, &[&[&str]]); 1] = [(READS_HELD, &[&["2"]])];
    let expected = answers(&cases, None);
    let statements = named(READS_HELD).to_vec();

    // Act
    let actual = outcomes(false, statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_check_a_table_read_beside_a_nested_with_list() {
    // Arrange
    let expected = refused(&READS_HIDDEN);

    // Act
    let actual = outcomes(true, READS_HIDDEN.to_vec());

    // Assert
    assert_eq!(actual, expected);
}
