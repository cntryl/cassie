//! A write reads a source without an alias by the name of the relation, also by
//! schema and name, and where the name needs quotes (#2219). The expected values
//! are those of PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

/// Relations with the rows `(1, 901)` and `(3, 903)`, as a write names them.
const RELATIONS: [&str; 4] = ["public.src", "public.vw", "app.vw", "public.mv"];

/// Tables with the same rows, whose names need quotes.
const QUOTED: [&str; 4] = ["\"we ird\"", "\"Two W\"", "\"a.b\"", "\"q\"\"t\""];

async fn prepare(session: &mut WireSession) {
    for sql in [
        "CREATE SCHEMA app",
        "CREATE TABLE held (id INT PRIMARY KEY, n INT)",
        "INSERT INTO held VALUES (1, 1), (2, 2)",
        "CREATE TABLE src (id INT, n INT)",
        "INSERT INTO src VALUES (1, 901), (3, 903)",
        "CREATE VIEW vw AS SELECT id, n FROM src",
        "CREATE VIEW app.vw AS SELECT id, n FROM public.src",
        "CREATE MATERIALIZED VIEW mv AS SELECT id, n FROM src",
    ] {
        session.rows(sql).await;
    }
    for table in QUOTED {
        for sql in [
            format!("CREATE TABLE {table} (id INT, n INT)"),
            format!("INSERT INTO {table} VALUES (1, 901), (3, 903)"),
        ] {
            session.rows(&sql).await;
        }
    }
}

fn cells(rows: &[[&str; 2]]) -> Rows {
    rows.iter()
        .map(|row| row.iter().map(|cell| Some((*cell).to_owned())).collect())
        .collect()
}

/// The rows of `held` after each kind of write that reads `source`.
async fn outcomes(session: &mut WireSession, source: &str) -> [Rows; 5] {
    let writes = [
        format!("UPDATE held SET n = {source}.n FROM {source} WHERE held.id = {source}.id"),
        format!("DELETE FROM held USING {source} WHERE held.id = {source}.id AND {source}.n < 500"),
        format!("DELETE FROM held USING {source} WHERE held.id = {source}.id"),
        format!(
            "MERGE INTO held USING {source} ON held.id = {source}.id \
             WHEN MATCHED AND {source}.n < 500 THEN DELETE"
        ),
        format!(
            "MERGE INTO held USING {source} ON held.id = {source}.id \
             WHEN MATCHED THEN UPDATE SET n = {source}.n + 1 \
             WHEN NOT MATCHED THEN INSERT (id, n) VALUES ({source}.id, {source}.n)"
        ),
    ];
    let mut held = Vec::new();
    for write in &writes {
        session.rows("BEGIN").await;
        session.rows(write).await;
        held.push(session.rows("SELECT id, n FROM held ORDER BY id").await);
        session.rows("ROLLBACK").await;
    }
    held.try_into().expect("one result for each write")
}

fn expected() -> [Rows; 5] {
    [
        cells(&[["1", "901"], ["2", "2"]]),
        cells(&[["1", "1"], ["2", "2"]]),
        cells(&[["2", "2"]]),
        cells(&[["1", "1"], ["2", "2"]]),
        cells(&[["1", "902"], ["2", "2"], ["3", "903"]]),
    ]
}

#[test]
fn should_name_a_view_by_schema_in_the_source_of_a_write() {
    // Arrange
    let expected = RELATIONS.map(|source| (source, expected()));

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut found = Vec::new();
        for source in RELATIONS {
            found.push((source, outcomes(&mut session, source).await));
        }
        found
    });

    // Assert
    assert_eq!(found.as_slice(), expected.as_slice());
}

#[test]
fn should_name_a_catalog_relation_by_schema_in_the_source_of_a_write() {
    // Arrange
    let expected = cells(&[["2", "2"]]);

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        session
            .rows(
                "DELETE FROM held USING pg_catalog.pg_class \
                 WHERE pg_catalog.pg_class.relname = 'src' AND held.id = 1",
            )
            .await;
        session
            .rows(
                "UPDATE held SET n = 0 FROM information_schema.tables \
                 WHERE information_schema.tables.table_name = 'missing'",
            )
            .await;
        session.rows("SELECT id, n FROM held ORDER BY id").await
    });

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_read_the_columns_of_a_source_whose_name_needs_quotes() {
    // Arrange
    let expected = QUOTED.map(|source| (source, expected()));

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut found = Vec::new();
        for source in QUOTED {
            found.push((source, outcomes(&mut session, source).await));
        }
        found
    });

    // Assert
    assert_eq!(found.as_slice(), expected.as_slice());
}

#[test]
fn should_refuse_a_quoted_target_that_is_also_an_unaliased_source() {
    // Arrange
    let expected = QUOTED.map(|table| (table, Some("42712".to_owned())));

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut found = Vec::new();
        for table in QUOTED {
            let write = format!("UPDATE {table} SET n = 1 FROM {table}");
            found.push((table, session.prepare_error(&write).await));
        }
        found
    });

    // Assert
    assert_eq!(found.as_slice(), expected.as_slice());
}
