use super::support_read_equivalence::{sql, with_fixture};
use cassie::types::Value;

fn assert_wildcard_index_result(
    table: &str,
    baseline: &cassie::executor::QueryResult,
    indexed: &cassie::executor::QueryResult,
    before: &serde_json::Value,
    after: &serde_json::Value,
) {
    assert_eq!(indexed.columns(), baseline.columns(), "{table}");
    assert_eq!(indexed.rows(), baseline.rows(), "{table}");
    let field_position = |name: &str| {
        baseline
            .columns()
            .iter()
            .position(|column| column.name == name)
            .unwrap_or_else(|| panic!("missing wildcard field {name}"))
    };
    let record_id_position = field_position("record_id");
    let camel_position = field_position("Camel");
    let dotted_position = field_position("Full.Name");
    assert_eq!(
        baseline
            .rows()
            .iter()
            .map(|row| row[record_id_position].clone())
            .collect::<Vec<_>>(),
        vec![
            Value::String("record-004".into()),
            Value::String("record-003".into())
        ]
    );
    assert_eq!(
        baseline.rows()[0][camel_position],
        Value::String("camel-4".into())
    );
    assert_eq!(
        baseline.rows()[0][dotted_position],
        Value::String("dotted-4".into())
    );
    assert_eq!(
        after["read_paths"]["ordered_bounded_scans"]
            .as_u64()
            .unwrap()
            - before["read_paths"]["ordered_bounded_scans"]
                .as_u64()
                .unwrap(),
        1,
        "{table} should execute one ordered index scan"
    );
    assert_eq!(
        after["read_paths"]["ordered_rows"].as_u64().unwrap()
            - before["read_paths"]["ordered_rows"].as_u64().unwrap(),
        2,
        "{table} should visit only the requested page"
    );
    let expected_index = format!("postgres.public.{table}_page_idx");
    assert_eq!(
        after["read_paths"]["last_index_scan_index"].as_str(),
        Some(expected_index.as_str()),
        "{table} should visit its selected scalar index"
    );
    assert_eq!(
        after["read_paths"]["collection_scan_rows"].as_u64(),
        before["read_paths"]["collection_scan_rows"].as_u64(),
        "{table} should not reconstruct a collection scan"
    );
}

fn ids(
    cassie: &cassie::app::Cassie,
    session: &cassie::app::CassieSession,
    statement: &str,
) -> Vec<Value> {
    let mut values = sql(cassie, session, statement)
        .rows()
        .iter()
        .map(|row| row.first().expect("identity").clone())
        .collect::<Vec<_>>();
    values.sort_by_key(|value| format!("{value:?}"));
    values
}

#[test]
fn should_preserve_constant_expression_bounds_after_scalar_index_creation() {
    // Arrange
    with_fixture("constant_index_bounds", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE constant_bounds (a INT, b TEXT)",
        );
        sql(
            cassie,
            session,
            "INSERT INTO constant_bounds VALUES (5,'five'),(6,'six')",
        );
        let predicates = [
            "a = CAST('5' AS INT)",
            "a = 5::INT",
            "a = abs(5)",
            "a = 2 + 3",
            "a = CASE WHEN true THEN 5 ELSE 6 END",
            "a >= CAST('5' AS INT)",
            "CAST('5' AS INT) = a",
            "a BETWEEN CAST('4' AS INT) AND 6",
            "b = lower('FIVE')",
        ];
        let baseline = predicates
            .iter()
            .map(|predicate| {
                ids(
                    cassie,
                    session,
                    &format!("SELECT a FROM constant_bounds WHERE {predicate}"),
                )
            })
            .collect::<Vec<_>>();
        sql(
            cassie,
            session,
            "CREATE INDEX constant_a ON constant_bounds(a)",
        );
        sql(
            cassie,
            session,
            "CREATE INDEX constant_b ON constant_bounds(b)",
        );
        // Act
        for (predicate, expected) in predicates.iter().zip(baseline) {
            let indexed = ids(
                cassie,
                session,
                &format!("SELECT a FROM constant_bounds WHERE {predicate}"),
            );
            // Assert
            assert_eq!(indexed, expected, "{predicate}");
        }
    });
}

#[test]
fn should_preserve_constant_bounds_across_scalar_index_shapes() {
    // Arrange
    with_fixture("constant_index_siblings", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE expression_bounds (a TEXT, b TEXT)",
        );
        sql(
            cassie,
            session,
            "INSERT INTO expression_bounds VALUES ('X','match'),('Y','other')",
        );
        sql(
            cassie,
            session,
            "CREATE INDEX expression_lower ON expression_bounds(lower(a))",
        );
        sql(
            cassie,
            session,
            "CREATE TABLE composite_bounds (a INT NOT NULL,b TEXT NOT NULL,c TEXT)",
        );
        sql(
            cassie,
            session,
            "INSERT INTO composite_bounds VALUES (1,'x','match'),(1,'y','other')",
        );
        sql(
            cassie,
            session,
            "CREATE INDEX composite_ab ON composite_bounds(a,b)",
        );
        sql(cassie, session, "CREATE VIEW bounds_view AS SELECT c FROM composite_bounds WHERE a = CAST('1' AS INT) AND b = lower('X')");
        sql(
            cassie,
            session,
            "CREATE TABLE primary_bounds (a INT PRIMARY KEY,b TEXT)",
        );
        sql(
            cassie,
            session,
            "INSERT INTO primary_bounds VALUES (5,'match'),(6,'other')",
        );
        // Act
        let results = [
            sql(
                cassie,
                session,
                "SELECT b FROM expression_bounds WHERE lower(a) = lower('X')",
            ),
            sql(
                cassie,
                session,
                "SELECT b FROM expression_bounds WHERE lower(a) = CAST('x' AS TEXT)",
            ),
            sql(
                cassie,
                session,
                "SELECT c FROM composite_bounds WHERE a = CAST('1' AS INT) AND b = 'x'",
            ),
            sql(cassie, session, "SELECT c FROM bounds_view"),
            cassie
                .execute_sql(
                    session,
                    "SELECT b FROM primary_bounds WHERE a = $1::INT",
                    vec![Value::Int64(5)],
                )
                .expect("parameter cast"),
        ];
        // Assert
        for result in results {
            assert_eq!(result.rows(), vec![vec![Value::String("match".into())]]);
        }
    });
}

#[test]
fn should_preserve_exact_integer_bounds_on_float_indexes() {
    // Arrange
    with_fixture("float_exact_index_bounds", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE float_bounds (id TEXT,x FLOAT)",
        );
        sql(cassie, session, "INSERT INTO float_bounds VALUES ('positive',9007199254740992.0),('negative',-9007199254740992.0)");
        let predicates = [
            "x = 9007199254740993",
            "x < 9007199254740993",
            "x > 9007199254740993",
            "x = -9007199254740993",
            "x <= -9007199254740993",
            "x >= -9007199254740993",
            "x = 9007199254740992",
        ];
        let baseline = predicates
            .iter()
            .map(|predicate| {
                ids(
                    cassie,
                    session,
                    &format!("SELECT id FROM float_bounds WHERE {predicate}"),
                )
            })
            .collect::<Vec<_>>();
        sql(
            cassie,
            session,
            "CREATE INDEX exact_float_x ON float_bounds(x)",
        );
        // Act
        for (predicate, expected) in predicates.iter().zip(baseline) {
            let indexed = ids(
                cassie,
                session,
                &format!("SELECT id FROM float_bounds WHERE {predicate}"),
            );
            // Assert
            assert_eq!(indexed, expected, "{predicate}");
        }
    });
}

#[test]
fn should_preserve_timestamp_varchar_index_comparisons() {
    // Arrange
    with_fixture("timestamp_varchar_index_equivalence", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE timestamp_varchar (id INT,code VARCHAR(40) NOT NULL)",
        );
        sql(cassie, session, "INSERT INTO timestamp_varchar VALUES (1,'2024-01-01T00:00:00Z'),(2,'2024-01-01T00:00:00.000000Z')");
        let query = "SELECT id FROM timestamp_varchar WHERE code = '2024-01-01T00:00:00Z'";
        let baseline = ids(cassie, session, query);
        sql(
            cassie,
            session,
            "CREATE INDEX timestamp_varchar_idx ON timestamp_varchar(code)",
        );
        // Act
        let indexed = ids(cassie, session, query);
        // Assert
        assert_eq!(indexed, baseline);
    });
}

#[test]
fn should_preserve_timestamp_text_expression_index_ordering() {
    // Arrange
    with_fixture(
        "timestamp_expression_order_equivalence",
        |cassie, session| {
            sql(
                cassie,
                session,
                "CREATE TABLE timestamp_order_expression (id INT,code TEXT NOT NULL)",
            );
            sql(cassie, session, "INSERT INTO timestamp_order_expression VALUES (1,'2024-01-01T00:00:00Z'),(2,'2024-01-01T00:00:00.000001Z')");
            let query =
                "SELECT id FROM timestamp_order_expression ORDER BY upper(code) ASC LIMIT 1";
            let baseline = sql(cassie, session, query);
            sql(cassie, session, "CREATE INDEX timestamp_order_expression_idx ON timestamp_order_expression(upper(code))");
            // Act
            let indexed = sql(cassie, session, query);
            // Assert
            assert_eq!(indexed.rows(), baseline.rows());
        },
    );
}

#[test]
fn should_use_ordered_scalar_index_for_quoted_wildcard_pages_in_both_storage_modes() {
    // Arrange
    with_fixture("wildcard_index_pages", |cassie, session| {
        let owner = "00112233-4455-6677-8899-aabbccddeeff";
        for (table, storage) in [
            ("wildcard_row", "row_store"),
            ("wildcard_column", "column_store"),
        ] {
            sql(
                cassie,
                session,
                &format!(
                    "CREATE TABLE {table} (partition_key TEXT NOT NULL, owner_id UUID NOT NULL, record_id TEXT NOT NULL, seq INT NOT NULL, payload TEXT, \"Camel\" TEXT NOT NULL, \"Full.Name\" TEXT NOT NULL) WITH (storage = {storage})"
                ),
            );
            sql(
                cassie,
                session,
                &format!(
                "INSERT INTO {table} VALUES ('p1','{owner}','record-001',1,'first','camel-1','dotted-1'),('p1','{owner}','record-002',2,'second','camel-2','dotted-2'),('p1','{owner}','record-003',3,'third','camel-3','dotted-3'),('p1','{owner}','record-004',4,'fourth','camel-4','dotted-4'),('p1','ffeeddcc-bbaa-9988-7766-554433221100','other-owner',5,'other owner','camel-x','dotted-x'),('p2','{owner}','other-partition',6,'other partition','camel-y','dotted-y')"
                ),
            );

            let statement = format!(
                "SELECT * FROM {table} WHERE partition_key = 'p1' AND owner_id = $1 ORDER BY seq DESC LIMIT 2"
            );
            let baseline = cassie
                .execute_sql(session, &statement, vec![Value::String(owner.into())])
                .expect(&statement);

            // Act
            sql(
                cassie,
                session,
                &format!("CREATE INDEX {table}_page_idx ON {table} (partition_key, owner_id, seq)"),
            );
            let before = cassie.metrics();
            let result = cassie
                .execute_sql(session, &statement, vec![Value::String(owner.into())])
                .expect(&statement);
            let after = cassie.metrics();

            // Assert
            assert_wildcard_index_result(table, &baseline, &result, &before, &after);
        }
    });
}

#[test]
fn should_preserve_timestamp_text_expression_index_comparisons() {
    // Arrange
    with_fixture(
        "timestamp_text_expression_equivalence",
        |cassie, session| {
            sql(
                cassie,
                session,
                "CREATE TABLE timestamp_expression (id INT,code TEXT)",
            );
            sql(cassie, session, "INSERT INTO timestamp_expression VALUES (1,'2024-01-01T00:00:00Z'),(2,'2024-01-01T00:00:00.000000Z'),(3,'ordinary')");
            let query =
                "SELECT id FROM timestamp_expression WHERE upper(code) = '2024-01-01T00:00:00Z'";
            let baseline = ids(cassie, session, query);
            sql(
                cassie,
                session,
                "CREATE INDEX timestamp_expression_idx ON timestamp_expression(upper(code))",
            );
            // Act
            let indexed = ids(cassie, session, query);
            // Assert
            assert_eq!(indexed, baseline);
        },
    );
}

#[test]
fn should_preserve_canonical_timestamp_text_comparisons_after_index_creation() {
    // Arrange
    with_fixture("timestamp_text_index_equivalence", |cassie, session| {
        sql(
            cassie,
            session,
            "CREATE TABLE timestamp_text (id INT,code TEXT NOT NULL)",
        );
        sql(cassie, session, "INSERT INTO timestamp_text VALUES (1,'2024-01-01T00:00:00Z'),(2,'2024-01-01T00:00:00.000000Z'),(3,'2024-01-01T00:00:00.000001Z'),(4,'ordinary')");
        let predicates = [
            "code = '2024-01-01T00:00:00Z'",
            "code = '2024-01-01T00:00:00.000Z'",
            "code > '2024-01-01T00:00:00Z'",
            "code <= '2024-01-01T00:00:00.000Z'",
            "code = 'ordinary'",
        ];
        let baseline = predicates
            .iter()
            .map(|predicate| {
                ids(
                    cassie,
                    session,
                    &format!("SELECT id FROM timestamp_text WHERE {predicate}"),
                )
            })
            .collect::<Vec<_>>();
        let ordered_baseline = sql(
            cassie,
            session,
            "SELECT id FROM timestamp_text ORDER BY code LIMIT 4",
        );
        sql(
            cassie,
            session,
            "CREATE INDEX timestamp_text_code ON timestamp_text(code)",
        );
        // Act
        for (predicate, expected) in predicates.iter().zip(baseline) {
            let indexed = ids(
                cassie,
                session,
                &format!("SELECT id FROM timestamp_text WHERE {predicate}"),
            );
            // Assert
            assert_eq!(indexed, expected, "{predicate}");
        }
        let ordered = sql(
            cassie,
            session,
            "SELECT id FROM timestamp_text ORDER BY code LIMIT 4",
        );
        assert_eq!(ordered.rows(), ordered_baseline.rows());
    });
}
