use std::sync::Arc;

use serde_json::json;

use super::{KeyDefinition, Reservations, UniqueRules};
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::types::extended::ExtendedType;
use crate::types::DataType;

fn start(statements: &[&str]) -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in statements {
        cassie
            .execute_sql(&session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    (cassie, session)
}

fn rules(cassie: &Cassie, session: &CassieSession, table: &str) -> Arc<UniqueRules> {
    let collection = cassie.midge.canonical_collection_name(table);
    cassie
        .unique_rules(Some(session), &collection)
        .expect("resolve rules")
}

#[test]
fn should_give_equal_values_one_key_whatever_their_spelling() {
    // Arrange
    let numeric = || DataType::Extended(ExtendedType::Numeric(None));
    let same = [
        (numeric(), json!("1.5"), json!("1.50")),
        (
            DataType::Extended(ExtendedType::Real),
            json!(0.1),
            json!("0.1"),
        ),
        (DataType::Float, json!(2), json!(2.0)),
        (
            DataType::Char { length: Some(4) },
            json!("ab"),
            json!("ab  "),
        ),
        (DataType::Date, json!("2024-01-02"), json!("2024-1-2")),
    ];
    let different = [
        (numeric(), json!("1.5"), json!("1.51")),
        (DataType::Float, json!(2), json!(3)),
        (DataType::Text, json!("ab"), json!("ab  ")),
        (DataType::Text, json!("1"), json!("1.0")),
    ];
    let key = |data_type: &DataType, value: &serde_json::Value| {
        KeyDefinition::of_column("k", data_type.clone())
            .key_of(&json!({"k": value}))
            .expect("derive key")
            .expect("key of a value")
    };

    // Act
    let same_keys = same.map(|(kind, one, two)| (key(&kind, &one) == key(&kind, &two), kind));
    let different_keys =
        different.map(|(kind, one, two)| (key(&kind, &one) == key(&kind, &two), kind));

    // Assert
    for (equal, data_type) in same_keys {
        assert!(equal, "{data_type:?} spellings of one value");
    }
    for (equal, data_type) in different_keys {
        assert!(!equal, "{data_type:?} values that differ");
    }
}

#[test]
fn should_check_a_primary_key_once_although_an_index_backs_it() {
    // Arrange
    let (cassie, session) = start(&[
        "CREATE TABLE keyed (id INT PRIMARY KEY, code TEXT UNIQUE, a INT, b INT, UNIQUE (a, b))",
    ]);

    // Act
    let rules = rules(&cassie, &session, "keyed");
    let names = rules
        .iter()
        .map(|rule| (rule.name().to_owned(), rule.constraint().is_some()))
        .collect::<Vec<_>>();
    let all_reserved = rules.iter().all(|rule| {
        matches!(
            rule.reservations,
            Reservations::Constraint(_) | Reservations::Index(_)
        )
    });

    // Assert
    assert_eq!(names.len(), 3, "{names:?}");
    assert_eq!(
        names.iter().filter(|(_, waits)| *waits).count(),
        2,
        "{names:?}"
    );
    assert!(all_reserved, "each check has to be one lookup");
}

#[test]
fn should_resolve_the_rules_of_a_table_once_per_statement() {
    // Arrange
    let (cassie, session) = start(&["CREATE TABLE cached (id INT PRIMARY KEY)"]);
    session.begin_transaction(None).expect("begin transaction");
    let batch = session.fork_statement_batch().expect("statement");
    let statement = batch.session();

    // Act
    let first = rules(&cassie, statement, "cached");
    let second = rules(&cassie, statement, "cached");
    statement.forget_unique_rules();
    let after_wait = rules(&cassie, statement, "cached");
    let session_first = rules(&cassie, &session, "cached");
    let session_second = rules(&cassie, &session, "cached");

    // Assert
    assert!(Arc::ptr_eq(&first, &second));
    assert!(!Arc::ptr_eq(&second, &after_wait));
    assert!(
        !Arc::ptr_eq(&session_first, &session_second),
        "a session outlives the schema changes of others"
    );
}
