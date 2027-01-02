//! Work that only its own loop can stop, and the memory that it gives back.
use super::*;
use cassie_runtime::controls::QueryCancellationHandle;
use std::time::Instant;

fn canceled() -> QueryExecutionControls {
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &crate::config::CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();
    controls
}

fn assert_canceled(result: &Result<Value, QueryError>, controls: &QueryExecutionControls) {
    assert!(matches!(
        result,
        Err(QueryError::Cassie(
            cassie_runtime::CassieError::QueryCanceled
        ))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn numbers(values: &[i64]) -> Value {
    Value::Array(
        crate::types::SqlArray::from_elements(values.iter().copied().map(Value::Int64).collect())
            .expect("array of numbers"),
    )
}

/// Refs #2848
#[test]
fn should_stop_filling_an_array_when_the_request_is_canceled() {
    // Arrange
    let controls = canceled();
    let args = [Value::Int64(7), numbers(&[100_000])];

    // Act
    let result = array_fill(&args, Some(&controls));

    // Assert
    assert_canceled(&result, &controls);
}

/// Refs #2848
#[test]
fn should_fill_every_element_when_an_array_is_made_in_parts() {
    // Arrange
    let length = i64::try_from(CHECKED_ELEMENTS).expect("length") * 2 + 1;
    let args = [Value::Int64(7), numbers(&[length])];

    // Act
    let result = array_fill(&args, None);

    // Assert
    let Ok(Value::Array(array)) = &result else {
        panic!("filled array: {result:?}");
    };
    assert_eq!(array.len(), CHECKED_ELEMENTS * 2 + 1);
    assert!(array
        .elements()
        .iter()
        .all(|element| matches!(element, Value::Int64(7))));
}

/// Refs #2849
#[test]
fn should_stop_building_element_output_when_the_request_is_canceled() {
    // Arrange
    let controls = canceled();
    let array = numbers(&[1, 2, 3]);
    let join = [array.clone(), Value::String(",".into())];
    let replace = [array, Value::Int64(1), Value::Int64(9)];

    // Act
    let text = array_to_string(&join, Some(&controls));
    let replaced = edits::replace(&replace, false, Some(&controls));

    // Assert
    assert_canceled(&text, &controls);
    assert_canceled(&replaced, &controls);
}

/// Refs #2849
#[test]
fn should_keep_element_output_unchanged_when_it_is_reserved_first() {
    // Arrange
    let array = Value::Array(
        crate::types::SqlArray::from_elements(vec![
            Value::Null,
            Value::String("a".into()),
            Value::Int64(5),
            Value::Null,
        ])
        .expect("mixed array"),
    );
    let text = |null_string: &[Value]| {
        let mut args = vec![array.clone(), Value::String("--".into())];
        args.extend_from_slice(null_string);
        array_to_string(&args, None).expect("array text")
    };

    // Act
    let skipped = text(&[]);
    let named = text(&[Value::String("*".into())]);
    let replaced = edits::replace(
        &[numbers(&[1, 2, 1]), Value::Int64(1), Value::Int64(9)],
        false,
        None,
    )
    .expect("replaced array");

    // Assert
    assert_eq!(skipped, Value::String("a--5".into()));
    assert_eq!(named, Value::String("*--a--5--*".into()));
    assert_eq!(replaced, numbers(&[9, 2, 9]));
}
