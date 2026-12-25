//! A quoted table name with capitals, or under a quoted schema, names its table
//! inside `LATERAL` as it does elsewhere. Expected rows are those of
//! `PostgreSQL` 18.6.

use super::support_pgwire as wire;
use super::support_type_metadata_contract::{assert_success, run_cycles};

const SETUP: [&str; 11] = [
    r#"CREATE TABLE "TW" (k INT PRIMARY KEY, v INT)"#,
    "CREATE TABLE s (k INT, w INT)",
    "CREATE TABLE tw (k INT, v INT)",
    r#"CREATE SCHEMA "Sch""#,
    r#"CREATE TABLE "Sch"."Tb" (v INT)"#,
    r#"CREATE TABLE "Sch".tb2 (v INT)"#,
    r#"INSERT INTO "TW" VALUES (1, 100)"#,
    "INSERT INTO s VALUES (7, 70)",
    "INSERT INTO tw VALUES (7, 33)",
    r#"INSERT INTO "Sch"."Tb" VALUES (5)"#,
    r#"INSERT INTO "Sch".tb2 VALUES (6)"#,
];

/// The rows of `frames` as text, or the error code.
fn answer(frames: &[(u8, Vec<u8>)]) -> String {
    if let Some(code) = wire::error_code(frames) {
        return format!("error {code}");
    }
    wire::data_rows(frames)
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|cell| cell.unwrap_or_else(|| "-".to_owned()))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The answers to the queries of `cases`, after `SETUP`.
fn answers(cases: &[(&str, &str)]) -> Vec<String> {
    let cycles = SETUP
        .iter()
        .chain(cases.iter().map(|(sql, _)| sql))
        .map(|sql| vec![wire::simple_query_frame(sql)])
        .collect();
    let frames = run_cycles("quoted-lateral-names", &[], cycles);
    for cycle in &frames[..SETUP.len()] {
        assert_success(cycle);
    }
    frames[SETUP.len()..]
        .iter()
        .map(|cycle| answer(cycle))
        .collect()
}

#[test]
fn should_resolve_a_quoted_own_table_qualifier_inside_lateral() {
    // Arrange
    let cases = [
        (
            r#"SELECT s.k, s.w, l.v FROM s CROSS JOIN LATERAL (SELECT "TW".v FROM "TW" WHERE "TW".k = 1) l"#,
            "7|70|100",
        ),
        (
            r#"SELECT s.k, s.w, l.v FROM s CROSS JOIN LATERAL (SELECT "TW".v + s.w AS v FROM "TW" WHERE "TW".k = 1 AND s.k = 7) l"#,
            "7|70|170",
        ),
        (
            r#"SELECT s.k, l.v FROM s CROSS JOIN LATERAL (SELECT public."TW".v FROM "TW") l"#,
            "7|100",
        ),
        (
            r#"SELECT s.k, l.v FROM s CROSS JOIN LATERAL (SELECT "public"."TW".v FROM "TW") l"#,
            "7|100",
        ),
        (
            r#"SELECT s.k, l.v FROM s CROSS JOIN LATERAL (SELECT postgres.public."TW".v FROM public."TW") l"#,
            "7|100",
        ),
        (
            r#"SELECT l.v FROM s CROSS JOIN LATERAL (SELECT "Sch"."Tb".v FROM "Sch"."Tb") l"#,
            "5",
        ),
        (
            r#"SELECT l.v FROM s CROSS JOIN LATERAL (SELECT "Tb".v FROM "Sch"."Tb") l"#,
            "5",
        ),
        (
            r#"SELECT l.v FROM s CROSS JOIN LATERAL (SELECT "Sch".tb2.v FROM "Sch".tb2) l"#,
            "6",
        ),
        (
            r#"SELECT l.v FROM s CROSS JOIN LATERAL (SELECT "TW"."v" FROM "TW" ORDER BY "TW".k) l"#,
            "100",
        ),
        (
            r#"SELECT l.v, l.n FROM s CROSS JOIN LATERAL (SELECT "TW".v, count(*) AS n FROM "TW" GROUP BY "TW".v HAVING "TW".v > 0) l"#,
            "100|1",
        ),
        (
            r#"SELECT l.v FROM s CROSS JOIN LATERAL (SELECT "TW".v FROM "TW" UNION ALL SELECT "TW".v FROM "TW") l"#,
            "100 100",
        ),
        (
            r#"SELECT l.v FROM "TW" CROSS JOIN LATERAL (SELECT "TW".v FROM "TW") l"#,
            "100",
        ),
        (
            r#"SELECT l.v FROM tw CROSS JOIN LATERAL (SELECT "TW".v FROM "TW") l"#,
            "100",
        ),
        (
            r#"SELECT s.k FROM s WHERE EXISTS (SELECT 1 FROM tw CROSS JOIN LATERAL (SELECT "TW".v FROM "TW" WHERE "TW".k = 1) l)"#,
            "7",
        ),
    ];

    // Act
    let answers = answers(&cases);

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_keep_reading_the_relation_that_a_lateral_qualifier_names() {
    // Arrange
    let cases = [
        (
            r#"SELECT l.v FROM tw CROSS JOIN LATERAL (SELECT tw.v FROM "TW") l"#,
            "33",
        ),
        (
            r#"SELECT l.v FROM "TW" CROSS JOIN LATERAL (SELECT "TW".v FROM tw) l"#,
            "100",
        ),
        (
            r#"SELECT s.k, l.v FROM s CROSS JOIN LATERAL (SELECT (SELECT public."TW".v) AS v FROM "TW") l"#,
            "7|100",
        ),
        (
            r#"SELECT s.k, l.k FROM s CROSS JOIN LATERAL (SELECT "TW".k FROM "TW" WHERE EXISTS (SELECT 1 FROM tw WHERE tw.k = "TW".k + 6)) l"#,
            "7|1",
        ),
        (
            r#"SELECT s.k, l.v FROM s CROSS JOIN LATERAL (SELECT v FROM "TW" WHERE k = 1) l"#,
            "7|100",
        ),
    ];

    // Act
    let answers = answers(&cases);

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}
