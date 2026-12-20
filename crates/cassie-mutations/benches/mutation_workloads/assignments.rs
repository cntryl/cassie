use cassie_core::types::{SqlArray, Value};
use cassie_mutations::write::array_assignment::{
    set_array_element, set_array_slice, slice_replacement, stored_array, ArrayAssignmentError,
};
use serde_json::{json, Value as Json};

pub(super) fn initial_array(width: i32) -> Json {
    json!((1..=width).collect::<Vec<_>>())
}

pub(super) fn should_preserve_array_bounds_across_growth(expected_length: i32, source: &Json) {
    // Arrange
    let mut array = stored_array(Some(source), false).unwrap();
    let replacement = slice_replacement(&Value::Json(json!([50, 60, 70])), false).unwrap();
    // Act
    set_array_element(&mut array, -1, Value::Int64(40)).unwrap();
    set_array_slice(
        &mut array,
        expected_length,
        expected_length + 2,
        &replacement,
    )
    .unwrap();
    // Assert
    let shape = &array.dimensions()[0];
    assert_eq!(shape.lower_bound, -1);
    assert_eq!(shape.length, expected_length + 4);
    // Untyped nested input keeps its JSON element carriers through storage.
    assert_eq!(
        array.elements()[..3],
        [Value::Int64(40), Value::Null, Value::Json(json!(1))]
    );
    assert_eq!(
        array.elements()[array.len() - 3..],
        [50, 60, 70].map(|value| Value::Json(json!(value)))
    );
}

pub(super) fn should_reject_invalid_array_assignments() {
    // Arrange
    let mut array = stored_array(Some(&json!([1, 2, 3])), false).unwrap();
    let replacement = slice_replacement(&Value::Json(json!([1])), false).unwrap();
    // Act
    let overflow = set_array_element(&mut array, i32::MAX, Value::Null);
    let too_short = set_array_slice(&mut array, 1, 2, &replacement);
    let invalid = slice_replacement(&Value::Bool(false), false);
    // Assert
    assert!(
        matches!(overflow, Err(ArrayAssignmentError::TypeInput(error)) if error.sqlstate == "54000")
    );
    assert_eq!(too_short, Err(ArrayAssignmentError::SourceArrayTooSmall));
    assert_eq!(
        invalid,
        Err(ArrayAssignmentError::General(
            "array slice assignment requires an array value".into()
        ))
    );
    assert_eq!(array.to_nested_json(), json!([1, 2, 3]));
}

pub(super) fn stored_and_replacement(width: i32) -> (Json, Value) {
    let plain = initial_array(width);
    let stored = stored_array(Some(&plain), false).unwrap().to_storage_json();
    (stored, Value::Json(json!([50, 60, 70])))
}

pub(super) fn apply_growth(width: i32, source: &Json, replacement: &Value) -> SqlArray {
    let mut array = stored_array(Some(source), false).unwrap();
    set_array_element(&mut array, -1, Value::Int64(40)).unwrap();
    let replacement = slice_replacement(replacement, false).unwrap();
    set_array_slice(&mut array, width, width + 2, &replacement).unwrap();
    array
}
