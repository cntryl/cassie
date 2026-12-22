//! An indexed filter whose ORDER BY the index does not provide: read the
//! matching candidates through the index, then sort them.

use super::support_read_equivalence::{sql, with_fixture};
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

const ROWS: i64 = 60;

fn seed(cassie: &Cassie, session: &CassieSession) {
    sql(
        cassie,
        session,
        "CREATE TABLE filtered_order (id INT PRIMARY KEY, a INT, b INT NOT NULL, w INT, s TEXT)",
    );
    let rows = (1..=ROWS)
        .map(|id| {
            // Every tenth row has no `a`; every seventh has a NULL sort key.
            let a = if id % 10 == 0 {
                "NULL".to_owned()
            } else {
                (id % 6).to_string()
            };
            let w = if id % 7 == 0 {
                "NULL".to_owned()
            } else {
                (id * 37 % 11).to_string()
            };
            format!("({id}, {a}, {}, {w}, 'note {:02}')", id % 4, id * 13 % 60)
        })
        .collect::<Vec<_>>()
        .join(", ");
    sql(
        cassie,
        session,
        &format!("INSERT INTO filtered_order VALUES {rows}"),
    );
}

fn explain(cassie: &Cassie, session: &CassieSession, statement: &str) -> String {
    let result = sql(cassie, session, &format!("EXPLAIN {statement}"));
    let Value::String(plan) = &result.rows()[0][0] else {
        panic!("EXPLAIN returns text");
    };
    plan.clone()
}

fn collection_scan_rows(cassie: &Cassie) -> u64 {
    cassie.metrics()["read_paths"]["collection_scan_rows"]
        .as_u64()
        .expect("collection scan rows")
}

/// Runs each statement without and then with `index`. Returns every statement
/// whose ordered rows changed, that missed `access_path`, or that scanned the
/// collection.
fn index_mismatches(
    cassie: &Cassie,
    session: &CassieSession,
    index: &str,
    statements: &[(&str, &str)],
) -> Vec<String> {
    let baseline = statements
        .iter()
        .map(|(statement, _)| sql(cassie, session, statement).rows().to_vec())
        .collect::<Vec<_>>();
    sql(cassie, session, index);
    let mut mismatches = Vec::new();
    for ((statement, access_path), expected) in statements.iter().zip(baseline) {
        let plan = explain(cassie, session, statement);
        let scanned = collection_scan_rows(cassie);
        let indexed = sql(cassie, session, statement);
        if expected.is_empty() || indexed.rows() != expected {
            mismatches.push(format!(
                "{statement}: {:?} not {expected:?}",
                indexed.rows()
            ));
        }
        if !plan.contains(&format!("access_path={access_path} ")) {
            mismatches.push(format!("{statement}: {plan}"));
        }
        if collection_scan_rows(cassie) != scanned {
            mismatches.push(format!("{statement}: scanned the collection"));
        }
    }
    mismatches
}

#[test]
fn should_seek_an_equality_index_when_ordering_by_an_unindexed_column() {
    // Arrange
    with_fixture("filtered_order_seek", |cassie, session| {
        seed(cassie, session);
        let statements = [
            (
                "SELECT id, w FROM filtered_order WHERE a = 3 ORDER BY id",
                "index_seek",
            ),
            (
                "SELECT id, w FROM filtered_order WHERE a = 3 ORDER BY w, id",
                "index_seek",
            ),
            (
                "SELECT id FROM filtered_order WHERE a = 3 ORDER BY w DESC, id DESC",
                "index_seek",
            ),
            (
                "SELECT id FROM filtered_order WHERE a = 3 ORDER BY w DESC NULLS LAST, id",
                "index_seek",
            ),
            (
                "SELECT id, s FROM filtered_order WHERE a = 3 ORDER BY w, id LIMIT 3",
                "index_seek",
            ),
            (
                "SELECT id, s FROM filtered_order WHERE a = 3 ORDER BY w, id LIMIT 3 OFFSET 2",
                "index_seek",
            ),
            (
                "SELECT a FROM filtered_order WHERE a = 3 ORDER BY s",
                "index_seek",
            ),
        ];

        // Act
        let mismatches = index_mismatches(
            cassie,
            session,
            "CREATE INDEX filtered_order_a ON filtered_order (a)",
            &statements,
        );

        // Assert
        assert_eq!(mismatches, Vec::<String>::new());
    });
}

#[test]
fn should_read_a_composite_index_prefix_when_it_does_not_provide_the_order() {
    // Arrange
    with_fixture("filtered_order_prefix", |cassie, session| {
        seed(cassie, session);
        let statements = [
            (
                "SELECT id, w FROM filtered_order WHERE a = 1 ORDER BY w, id",
                "prefix_scan",
            ),
            (
                "SELECT id FROM filtered_order WHERE a = 1 ORDER BY b, w, id",
                "prefix_scan",
            ),
            (
                "SELECT id FROM filtered_order WHERE a = 1 AND b = 3 ORDER BY w, id LIMIT 2",
                "prefix_scan",
            ),
            (
                "SELECT id FROM filtered_order WHERE a = 1 AND b > 0 ORDER BY w, id",
                "range_scan",
            ),
        ];

        // Act
        let mismatches = index_mismatches(
            cassie,
            session,
            "CREATE INDEX filtered_order_a_b ON filtered_order (a, b)",
            &statements,
        );

        // Assert
        assert_eq!(mismatches, Vec::<String>::new());
    });
}

#[test]
fn should_prefer_an_index_that_provides_the_order_for_a_page() {
    // Arrange
    with_fixture("filtered_order_preference", |cassie, session| {
        seed(cassie, session);
        let statement = "SELECT id FROM filtered_order WHERE a = 1 ORDER BY b LIMIT 1";
        sql(
            cassie,
            session,
            "CREATE INDEX filtered_order_a ON filtered_order (a)",
        );
        sql(
            cassie,
            session,
            "CREATE INDEX filtered_order_a_b ON filtered_order (a, b)",
        );

        // Act
        let plan = explain(cassie, session, statement);

        // Assert
        assert!(plan.contains("access_path=ordered_bounded_scan "), "{plan}");
        assert!(plan.contains("filtered_order_a_b "), "{plan}");
    });
}

#[test]
fn should_keep_rows_that_a_nullable_index_key_omits() {
    // Arrange
    with_fixture("filtered_order_nulls", |cassie, session| {
        seed(cassie, session);
        let statement = "SELECT id, w FROM filtered_order WHERE a = 5 ORDER BY s";
        let expected = sql(cassie, session, statement).rows().to_vec();
        assert!(expected.iter().any(|row| row[1] == Value::Null));

        // Act
        sql(
            cassie,
            session,
            "CREATE INDEX filtered_order_a_w ON filtered_order (a, w)",
        );
        let actual = sql(cassie, session, statement);

        // Assert
        assert_eq!(actual.rows(), expected);
    });
}
