use super::support_read_equivalence::{sql, with_fixture};
use cassie::types::Value;

#[test]
fn should_preserve_zero_limit_in_ordered_top_k() {
    // Arrange
    with_fixture("zero_limit_ordered", |cassie, session| {
        sql(cassie, session, "CREATE TABLE zero_ordered (v INT, w TEXT)");
        sql(
            cassie,
            session,
            "INSERT INTO zero_ordered VALUES (1,'a'),(2,'b'),(3,'c')",
        );
        // Act
        for tail in [
            "ORDER BY v LIMIT 0",
            "ORDER BY v DESC LIMIT 0",
            "ORDER BY w LIMIT 0 OFFSET 1",
            "LIMIT 0",
        ] {
            let result = sql(
                cassie,
                session,
                &format!("SELECT v FROM zero_ordered {tail}"),
            );
            // Assert
            assert!(result.rows().is_empty(), "{tail}: {:?}", result.rows());
        }
    });
}

#[test]
fn should_preserve_typed_row_identity_range_predicates_with_limit() {
    // Arrange
    with_fixture("typed_identity_keyset", |cassie, session| {
        sql(cassie, session, "CREATE TABLE keyset_types (v TEXT)");
        sql(
            cassie,
            session,
            "INSERT INTO keyset_types VALUES ('a'),('b'),('c')",
        );
        // Act
        let outcomes = [
            ("NULL", vec![]),
            ("$1", vec![Value::Null]),
            ("0", vec![]),
            ("$1", vec![Value::Int64(0)]),
        ]
        .map(|(bound, params)| {
            ["ASC", "DESC"].map(|direction| {
                let statement = format!(
                    "SELECT v FROM keyset_types WHERE _id >= {bound} ORDER BY _id {direction}"
                );
                ["", " LIMIT 10"].map(|limit| {
                    cassie
                        .execute_sql(session, &format!("{statement}{limit}"), params.clone())
                        .map(|result| result.rows().to_vec())
                        .map_err(|error| error.to_string())
                })
            })
        });

        // Assert
        let [null_literal, null_parameter, number_literal, number_parameter] = outcomes;
        for [baseline, bounded] in null_literal.into_iter().chain(null_parameter) {
            assert_eq!(baseline, Ok(Vec::new()));
            assert_eq!(bounded, baseline);
        }
        for [baseline, bounded] in number_literal.into_iter().chain(number_parameter) {
            assert!(baseline.is_err(), "{baseline:?}");
            assert_eq!(bounded, baseline);
        }
    });
}

/// `PostgreSQL` has no operator that compares text with a boolean, whether the
/// boolean is a literal or a parameter of that type.
#[test]
fn should_refuse_a_row_identity_range_against_a_boolean() {
    // Arrange
    with_fixture("boolean_identity_keyset", |cassie, session| {
        sql(cassie, session, "CREATE TABLE keyset_booleans (v TEXT)");
        let bounds = [("true", vec![]), ("$1", vec![Value::Bool(true)])];

        // Act
        let refusals = bounds.map(|(bound, params)| {
            let statement =
                format!("SELECT v FROM keyset_booleans WHERE _id >= {bound} ORDER BY _id");
            ["", " LIMIT 10"].map(|limit| {
                cassie
                    .execute_sql(session, &format!("{statement}{limit}"), params.clone())
                    .expect_err("text has no order against a boolean")
                    .to_string()
            })
        });

        // Assert
        for [baseline, bounded] in refusals {
            assert_eq!(baseline, bounded);
            assert!(
                baseline.contains("must have BOOLEAN type (found Text)"),
                "{baseline}"
            );
        }
    });
}

#[test]
fn should_preserve_ordered_top_k_on_column_store_tables() {
    // Arrange
    with_fixture("column_ordered_equivalence", |cassie, session| {
        for (table, suffix) in [
            ("ordered_rows", ""),
            ("ordered_columns", " WITH (storage = column_store)"),
        ] {
            sql(
                cassie,
                session,
                &format!("CREATE TABLE {table} (doc_id TEXT, score INT){suffix}"),
            );
            sql(
                cassie,
                session,
                &format!("INSERT INTO {table} VALUES ('d1',1),('d2',2),('d3',3)"),
            );
        }
        // Act
        for tail in [
            "ORDER BY score LIMIT 2",
            "ORDER BY score DESC LIMIT 1",
            "ORDER BY score LIMIT 1 OFFSET 1",
            "ORDER BY doc_id LIMIT 2",
            "ORDER BY score LIMIT 0",
        ] {
            let baseline = sql(
                cassie,
                session,
                &format!("SELECT doc_id FROM ordered_rows {tail}"),
            );
            let column = sql(
                cassie,
                session,
                &format!("SELECT doc_id FROM ordered_columns {tail}"),
            );
            // Assert
            assert_eq!(column.rows(), baseline.rows(), "{tail}");
        }
    });
}
