//! The Pagila sample database: views, catalog queries and application queries,
//! compared with PostgreSQL 19.

use crate::support_sql_script::{on, Database, Step};

macro_rules! tables {
    ($($name:literal),+) => {
        [$(($name, include_bytes!(concat!("../corpus/pagila/", $name, ".csv.zst")).as_slice())),+]
    };
}

/// A database that is not the default one, as applications use it.
fn in_pagila(text: &str) -> Step {
    on("pagila", text).in_database("pagila")
}

fn unpacked(packed: &[u8]) -> String {
    String::from_utf8(zstd::decode_all(packed).expect("unpack a file")).expect("UTF-8 text")
}

fn statements(script: &str) -> impl Iterator<Item = Step> + '_ {
    script
        .split_inclusive(";\n")
        .filter(|statement| !statement.trim().is_empty())
        .map(|statement| in_pagila(statement.trim()).succeeds())
}

/// Creates the schema and copies the rows, parents first.
fn loaded() -> Database {
    let mut database = Database::with(&["CREATE DATABASE pagila"]);
    let mut steps = statements(include_str!("../corpus/pagila/schema.sql")).collect::<Vec<_>>();
    // COPY does not read enum values from CSV, so these rows are an INSERT.
    let films = unpacked(include_bytes!("../corpus/pagila/film.sql.zst"));
    let mut films = Some(statements(&films).collect::<Vec<_>>());
    for (table, packed) in tables![
        "country",
        "city",
        "address",
        "language",
        "category",
        "actor",
        "film_actor",
        "film_category",
        "store",
        "staff",
        "customer",
        "inventory",
        "rental",
        "payment"
    ] {
        if table == "film_actor" {
            steps.extend(films.take().into_iter().flatten());
        }
        let rows = unpacked(packed);
        steps.push(
            in_pagila(&format!("COPY {table} FROM STDIN WITH (FORMAT csv)"))
                .completes(&format!("COPY {}", rows.lines().count()))
                .copy_input(rows),
        );
    }
    steps.push(in_pagila("REFRESH MATERIALIZED VIEW rental_by_category").succeeds());
    let failure = database.differences(&steps);
    assert!(failure.is_empty(), "{failure}");
    database
}

/// The queries of `answers.txt`, each a line after `-- ` with its rows below.
fn questions() -> Vec<Step> {
    let answers = include_str!("../corpus/pagila/answers.txt");
    format!("\n{answers}")
        .split("\n-- ")
        .skip(1)
        .map(|entry| {
            let mut lines = entry.lines();
            let query = lines.next().expect("a query");
            in_pagila(query).returns(&lines.collect::<Vec<_>>())
        })
        .collect()
}

/// Refs #2771.
#[test]
fn should_answer_the_pagila_queries_like_postgresql() {
    // Arrange
    let mut database = loaded();
    let questions = questions();

    // Act
    let differences = database.differences(&questions);

    // Assert
    assert_eq!(questions.len(), 29);
    assert!(differences.is_empty(), "{differences}");
}
