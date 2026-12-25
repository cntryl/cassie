//! A write reads its target in its subqueries, although an inner relation's
//! name differs from the target's only in case. Expected rows come from
//! PostgreSQL 18.6.

use super::outer_id_in_writes::answer;
use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 6] = [
    "CREATE TABLE \"Mix\" (u INT, v INT)",
    "CREATE TABLE mix (u INT, w INT)",
    "CREATE TABLE oth (u INT, w INT)",
    "INSERT INTO \"Mix\" VALUES (1, 10), (2, 20)",
    "INSERT INTO mix VALUES (1, 100), (5, 500)",
    "INSERT INTO oth VALUES (1, 100)",
];

const UPPER: &str = "SELECT u, v FROM \"Mix\" ORDER BY u";
const LOWER: &str = "SELECT u, w FROM mix ORDER BY u";

fn fixture() -> SqlFixture {
    sql_fixture("case-twin-outer-writes", &SETUP)
}

/// A statement, the query that reads its effect, what it returns and what that
/// query then reads.
type Case<'a> = (&'a str, &'a str, &'a str, &'a str);

type Outcome<'a> = (&'a str, String, String);

fn outcomes<'a>(cases: &[Case<'a>]) -> Vec<Outcome<'a>> {
    cases
        .iter()
        .map(|(statement, after, _, _)| {
            let fixture = fixture();
            let returned = answer(&fixture, statement);
            (*statement, returned, answer(&fixture, after))
        })
        .collect()
}

fn expected<'a>(cases: &[Case<'a>]) -> Vec<Outcome<'a>> {
    cases
        .iter()
        .map(|(statement, _, returned, rows)| {
            (*statement, (*returned).to_owned(), (*rows).to_owned())
        })
        .collect()
}

#[test]
fn should_delete_by_the_outer_table_beside_its_twin() {
    // Arrange
    let cases = [
        (
            "DELETE FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u)",
            UPPER,
            "",
            "2|20",
        ),
        (
            "DELETE FROM mix WHERE NOT EXISTS (SELECT 1 FROM \"Mix\" WHERE \"Mix\".u = mix.u)",
            LOWER,
            "",
            "1|100",
        ),
        (
            "DELETE FROM \"Mix\" WHERE EXISTS (SELECT 1 FROM oth WHERE oth.u = \"Mix\".u)",
            UPPER,
            "",
            "2|20",
        ),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_update_by_the_outer_table_beside_its_twin() {
    // Arrange
    let cases = [
        (
            "UPDATE \"Mix\" SET v = (SELECT count(*) FROM mix WHERE mix.u = \"Mix\".u)",
            UPPER,
            "",
            "1|1 2|0",
        ),
        (
            "UPDATE \"Mix\" SET v = 0 WHERE u IN (SELECT mix.u FROM mix WHERE mix.u = \"Mix\".u)",
            UPPER,
            "",
            "1|0 2|20",
        ),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_delete_by_an_alias_that_differs_in_case() {
    // Arrange
    let cases = [
        ("DELETE FROM \"Mix\" AS \"P\" WHERE EXISTS (SELECT 1 FROM mix AS p WHERE p.u = \"P\".u)", UPPER, "", "2|20"),
        ("DELETE FROM \"Mix\" AS p WHERE EXISTS (SELECT 1 FROM mix AS \"P\" WHERE \"P\".u = p.u)", UPPER, "", "2|20"),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_return_a_subquery_that_reads_the_written_row() {
    // Arrange
    let cases = [
        ("DELETE FROM \"Mix\" WHERE u = 1 RETURNING (SELECT count(*) FROM mix WHERE mix.u = \"Mix\".u + 4)", UPPER, "1", "2|20"),
        ("UPDATE \"Mix\" SET v = v WHERE u = 1 RETURNING (SELECT count(*) FROM mix WHERE mix.u = \"Mix\".u + 4)", UPPER, "1", "1|10 2|20"),
        ("DELETE FROM mix AS o RETURNING w, (SELECT count(*) FROM mix WHERE mix.u = o.u + 4)", LOWER, "100|1 500|0", ""),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_merge_by_the_target_beside_its_twin() {
    // Arrange
    let cases = [(
        "MERGE INTO \"Mix\" USING oth ON \"Mix\".u = oth.u WHEN MATCHED AND EXISTS (SELECT 1 FROM mix WHERE mix.u = \"Mix\".u + 4) THEN DELETE",
        UPPER,
        "",
        "2|20",
    )];

    // Act
    let actual = outcomes(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_reject_the_wrong_case_qualifier_of_a_write_target_in_a_subquery() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2292-wrong-case-write-target-subquery",
        &[
            r#"CREATE SCHEMA "S3""#,
            r#"CREATE TABLE "S3"."W4" (id INT PRIMARY KEY, v INT)"#,
            "CREATE SCHEMA s3",
            r#"CREATE TABLE s3."W4" (id INT PRIMARY KEY, v INT)"#,
            "CREATE TABLE src (id INT)",
            r#"INSERT INTO "S3"."W4" VALUES (1, 0)"#,
            r#"INSERT INTO s3."W4" VALUES (2, 0)"#,
            "INSERT INTO src VALUES (1), (2)",
        ],
    );

    // Act
    let wrong = fixture.error(
        r#"UPDATE "S3"."W4" SET v = 1
           WHERE EXISTS (SELECT 1 FROM src
                         WHERE src.id = S3."W4".id)"#,
    );
    let upper = fixture.execute(
        r#"UPDATE "S3"."W4" SET v = 1
           WHERE EXISTS (SELECT 1 FROM src
                         WHERE src.id = "S3"."W4".id)"#,
    );
    let lower = fixture.execute(
        r#"UPDATE s3."W4" SET v = 2
           WHERE EXISTS (SELECT 1 FROM src
                         WHERE src.id = s3."W4".id)"#,
    );

    // Assert
    assert_eq!(wrong.sql_state(), "42P01");
    upper.expect("upper-case schema target qualifier");
    lower.expect("lower-case schema target qualifier");
    assert_eq!(
        fixture.rows(r#"SELECT id, v FROM "S3"."W4""#),
        vec![vec![Value::Int64(1), Value::Int64(1)]]
    );
    assert_eq!(
        fixture.rows(r#"SELECT id, v FROM s3."W4""#),
        vec![vec![Value::Int64(2), Value::Int64(2)]]
    );
}
