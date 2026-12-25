use super::*;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use cassie_runtime::controls::QueryCancellationHandle;
use std::time::Instant;

impl Context<'_> {
    /// The new values of the stored rows alone.
    fn evaluate(
        &self,
        table: &str,
        field: &str,
        data_type: &DataType,
        expression: &Expr,
    ) -> Result<Prepared, QueryError> {
        self.stored_rows(&self.rewrite(table, field, data_type, expression)?)
    }
}

fn fixture() -> (CassieSession, Cassie) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("using-array-setup", None);
    for sql in [
        "CREATE TABLE char_using(id INT PRIMARY KEY,items CHAR(3)[],amount TEXT)",
        "INSERT INTO char_using VALUES(1,'[-2:-1]={x,NULL}'::CHAR(3)[],'0')",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("small source fixture");
    }
    (session, cassie)
}

fn numeric() -> DataType {
    DataType::Extended(crate::types::extended::ExtendedType::Numeric(None))
}

fn assert_unmodified(cassie: &Cassie, session: &CassieSession) {
    let result = cassie
        .execute_sql(session, "SELECT amount FROM char_using", vec![])
        .expect("original amount");
    assert_eq!(result.rows(), &[vec![Value::String("0".into())]]);
}

#[test]
fn should_retain_using_output_admission_until_prepared_values_are_released() {
    // Arrange
    let (session, cassie) = fixture();
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let context = Context {
        cassie: &cassie,
        session: Some(&session),
        controls: &controls,
    };
    let expression = crate::sql::parser::parse_expression("octet_length(items[-2])::NUMERIC")
        .expect("using expression");

    // Act
    let prepared = context
        .evaluate("char_using", "amount", &numeric(), &expression)
        .expect("prepared conversion");
    let retained = controls.current_query_memory_bytes();

    // Assert
    assert!(prepared.accounted_bytes() > 0);
    assert!(retained >= prepared.accounted_bytes());
    assert_eq!(
        prepared.as_slice()[0].1["amount"],
        serde_json::Value::String("3".into())
    );
    assert_unmodified(&cassie, &session);
    drop(prepared);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_refuse_a_drop_of_a_column_added_in_the_same_alter_table() {
    // Arrange
    let (session, cassie) = fixture();

    // Act
    let error = cassie
        .execute_sql(
            &session,
            "ALTER TABLE char_using ADD COLUMN c INT, DROP COLUMN c",
            vec![],
        )
        .expect_err("the column was absent when the statement began");

    // Assert
    assert_eq!(error.sql_state(), "42703");
    assert_unmodified(&cassie, &session);
    let missing = cassie
        .execute_sql(&session, "SELECT c FROM char_using", vec![])
        .expect_err("the added column was never published");
    assert_eq!(missing.sql_state(), "42703");
}

#[test]
fn should_reject_using_padding_before_any_rewrite_mutation() {
    // Arrange
    let (session, cassie) = fixture();
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 64 * 1024,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let context = Context {
        cassie: &cassie,
        session: Some(&session),
        controls: &controls,
    };
    let expression =
        crate::sql::parser::parse_expression("octet_length((items::CHAR(1000000)[])[-2])::NUMERIC")
            .expect("using expansion");

    // Act
    let result = context.evaluate("char_using", "amount", &numeric(), &expression);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_unmodified(&cassie, &session);
}

#[test]
fn should_cancel_using_preparation_before_rewrite_mutation() {
    // Arrange
    let (session, cassie) = fixture();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let context = Context {
        cassie: &cassie,
        session: Some(&session),
        controls: &controls,
    };
    let expression = crate::sql::parser::parse_expression("octet_length(items[-2])::NUMERIC")
        .expect("using expression");
    AFTER_PREPARED.with(|slot| *slot.borrow_mut() = Some(cancellation));

    // Act
    let result = context.evaluate("char_using", "amount", &numeric(), &expression);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_unmodified(&cassie, &session);
}

#[test]
fn should_keep_prepared_using_owners_until_the_rewrite_boundary() {
    // Arrange
    let (session, cassie) = fixture();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let context = Context {
        cassie: &cassie,
        session: Some(&session),
        controls: &controls,
    };
    let expression = crate::sql::parser::parse_expression("octet_length(items[-2])::NUMERIC")
        .expect("using expression");
    let target = DataType::parse_sql("NUMERIC(20,2)").expect("selected target");
    BEFORE_REWRITE.with(|slot| *slot.borrow_mut() = Some(cancellation));
    AT_REWRITE.with(|slot| slot.set((0, 0, 0)));

    // Act
    let result = context.apply("char_using", "amount", &target, &expression);
    let (prepared, writes, live) = AT_REWRITE.with(std::cell::Cell::get);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
    assert!(prepared > 0);
    assert!(writes > 0);
    assert!(live >= prepared + writes);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_unmodified(&cassie, &session);
}

#[test]
fn should_admit_an_inbound_child_before_validating_a_retyped_parent() {
    // Arrange
    let (session, cassie) = fixture();
    for sql in [
        "CREATE TABLE child (pid INT REFERENCES char_using(id), padding TEXT)",
        "INSERT INTO child VALUES (1, repeat('a', 32768))",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 16 * 1024,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let context = Context {
        cassie: &cassie,
        session: Some(&session),
        controls: &controls,
    };
    let schema = cassie.catalog.get_schema("char_using").expect("parent");
    let rows = [(schema.collection.clone(), serde_json::json!({"id": 1}))];

    // Act
    let result = context.validate_inbound_references(&schema, &rows, &["id"]);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_unmodified(&cassie, &session);
}

#[test]
fn should_stop_inbound_validation_between_child_rows_when_canceled() {
    // Arrange
    let (session, cassie) = fixture();
    for sql in [
        "CREATE TABLE child (pid INT REFERENCES char_using(id))",
        "INSERT INTO child VALUES (1), (1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let context = Context {
        cassie: &cassie,
        session: Some(&session),
        controls: &controls,
    };
    let schema = cassie.catalog.get_schema("char_using").expect("parent");
    let rows = [(schema.collection.clone(), serde_json::json!({"id": 1}))];
    AFTER_INBOUND_CHILD.with(|slot| *slot.borrow_mut() = Some(cancellation));

    // Act
    let result = context.validate_inbound_references(&schema, &rows, &["id"]);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_unmodified(&cassie, &session);
}
