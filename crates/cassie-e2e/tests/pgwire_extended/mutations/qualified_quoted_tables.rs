//! A write names a column by schema, table and column, as Prisma does, also
//! where the schema or the table has capitals (#2219). The expected values are
//! those of PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const TABLES: [&str; 5] = [
    "\"public\".\"User\"",
    "public.\"user\"",
    "app.\"User\"",
    "\"App\".users",
    "\"App\".\"User\"",
];

async fn prepare(session: &mut WireSession) {
    for sql in ["CREATE SCHEMA app", "CREATE SCHEMA \"App\""] {
        session.rows(sql).await;
    }
    for table in TABLES {
        let columns = "(id INT PRIMARY KEY, \"userName\" TEXT)";
        session
            .rows(&format!("CREATE TABLE {table} {columns}"))
            .await;
        session
            .rows(&format!("INSERT INTO {table} VALUES (1, 'a'), (2, 'b')"))
            .await;
    }
    session.rows("CREATE TABLE other (id INT, v INT)").await;
    session
        .rows("INSERT INTO other VALUES (1, 0), (2, 0)")
        .await;
}

fn cells(rows: &[&[&str]]) -> Rows {
    rows.iter()
        .map(|row| row.iter().map(|cell| Some((*cell).to_owned())).collect())
        .collect()
}

#[test]
fn should_name_a_column_by_schema_and_table_in_a_write() {
    // Arrange
    let updated = cells(&[&["1", "z"]]);
    let joined = cells(&[&["2", "7"]]);
    let deleted = cells(&[&["1"]]);
    let left = cells(&[&["0"]]);
    let expected = TABLES.map(|table| {
        let rows = [&updated, &joined, &deleted, &left].map(Clone::clone);
        (table, rows)
    });

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session).await;
        let mut outcomes = Vec::new();
        for table in TABLES {
            let update = format!(
                "UPDATE {table} SET \"userName\" = $1 WHERE ({table}.\"id\" = $2 AND 1=1) \
                 RETURNING {table}.\"id\", {table}.\"userName\""
            );
            let updated = session.extended_rows(&update, &["z", "1"]).await;
            let source = format!(
                "UPDATE other SET v = {table}.id + 5 FROM {table} \
                 WHERE other.id = {table}.id AND {table}.\"userName\" = $1 \
                 RETURNING other.id, other.v"
            );
            let joined = session.extended_rows(&source, &["b"]).await;
            let merge = format!(
                "MERGE INTO {table} USING other ON {table}.id = other.id \
                 WHEN MATCHED AND {table}.\"userName\" = 'b' THEN DELETE"
            );
            session.rows(&merge).await;
            let delete = format!(
                "DELETE FROM {table} WHERE ({table}.\"id\" = $1 AND 1=1) RETURNING {table}.\"id\""
            );
            let deleted = session.extended_rows(&delete, &["1"]).await;
            let left = session.rows(&format!("SELECT count(*) FROM {table}")).await;
            outcomes.push((table, [updated, joined, deleted, left]));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes.as_slice(), expected.as_slice());
}
