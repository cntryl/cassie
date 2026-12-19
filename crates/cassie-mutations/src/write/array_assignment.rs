//! UPDATE array element and slice assignment over stored SQL arrays.

use cassie_core::types::{ArrayDimension, DataType, SqlArray, TypeInputError, Value};
use serde_json::Value as JsonValue;

/// An array assignment was rejected before any row was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArrayAssignmentError {
    /// A general UPDATE array error with the engine-facing message.
    General(String),
    /// A dimension bound was rejected with its PostgreSQL SQLSTATE.
    TypeInput(TypeInputError),
    /// The replacement array has fewer elements than the slice requires (2202E).
    SourceArrayTooSmall,
}

/// Decode the stored array for an UPDATE target field.
///
/// # Errors
/// Returns [`ArrayAssignmentError::General`] when the stored JSON is not a
/// valid array representation.
pub fn stored_array(
    current: Option<&JsonValue>,
    element_is_json: bool,
) -> Result<SqlArray, ArrayAssignmentError> {
    match current {
        Some(value) if value.is_null() => Ok(SqlArray::empty()),
        Some(value)
            if value
                .as_object()
                .is_some_and(|object| object.contains_key("$cassie_array_v1")) =>
        {
            SqlArray::from_storage_json(value).map_err(ArrayAssignmentError::General)
        }
        Some(value) => SqlArray::from_nested_json(value, element_is_json)
            .map_err(ArrayAssignmentError::General),
        None => Ok(SqlArray::empty()),
    }
}

/// Build the one-dimensional replacement for a slice assignment.
///
/// # Errors
/// Returns [`ArrayAssignmentError::General`] when the assigned value is not an
/// array or a JSON array that cannot be decoded.
pub fn slice_replacement(
    assigned: &Value,
    element_is_json: bool,
) -> Result<SqlArray, ArrayAssignmentError> {
    match assigned {
        Value::Array(array) => Ok(array.clone()),
        Value::Json(value) if value.is_array() => {
            SqlArray::from_nested_json(value, element_is_json)
                .map_err(ArrayAssignmentError::General)
        }
        _ => Err(ArrayAssignmentError::General(
            "array slice assignment requires an array value".into(),
        )),
    }
}

/// The element type's JSON-ness used when decoding nested array input.
#[must_use]
pub fn element_is_json(element_type: &DataType) -> bool {
    matches!(element_type, DataType::Json | DataType::Jsonb)
}

/// Assign one element at `index`, growing the array as PostgreSQL does.
///
/// # Errors
/// Returns [`ArrayAssignmentError`] for multi-dimensional arrays, overflowing
/// bounds, or allocation failure while expanding the array.
pub fn set_array_element(
    array: &mut SqlArray,
    index: i32,
    value: Value,
) -> Result<(), ArrayAssignmentError> {
    if array.dimensions().is_empty() {
        *array = SqlArray::new(
            vec![ArrayDimension {
                length: 1,
                lower_bound: index,
            }],
            vec![value],
        )
        .map_err(ArrayAssignmentError::General)?;
        return Ok(());
    }
    if array.dimensions().len() != 1 {
        return Err(ArrayAssignmentError::General(
            "array element assignment requires a one-dimensional array".into(),
        ));
    }
    let dimension = array.dimensions()[0];
    let upper_bound = dimension
        .lower_bound
        .checked_add(dimension.length - 1)
        .ok_or_else(|| ArrayAssignmentError::General("array upper bound exceeds INT4".into()))?;
    check_grown_bounds(dimension.lower_bound.min(index), upper_bound.max(index))?;
    let mut elements = array.elements().to_vec();
    let mut lower_bound = dimension.lower_bound;
    if index < lower_bound {
        let prefix = usize::try_from(lower_bound.checked_sub(index).ok_or_else(|| {
            ArrayAssignmentError::General("array subscript is out of range".into())
        })?)
        .map_err(|_| ArrayAssignmentError::General("array dimension exceeds INT4".into()))?;
        let mut expanded = Vec::new();
        expanded
            .try_reserve(prefix.saturating_add(elements.len()))
            .map_err(|error| {
                ArrayAssignmentError::General(format!("cannot expand array: {error}"))
            })?;
        expanded.resize(prefix, Value::Null);
        expanded.append(&mut elements);
        elements = expanded;
        lower_bound = index;
    }
    let relative_index = index
        .checked_sub(lower_bound)
        .ok_or_else(|| ArrayAssignmentError::General("array subscript is out of range".into()))?;
    let position = usize::try_from(relative_index)
        .map_err(|_| ArrayAssignmentError::General("array subscript is out of range".into()))?;
    if index > upper_bound {
        let new_length = usize::try_from(
            index
                .checked_sub(lower_bound)
                .and_then(|relative| relative.checked_add(1))
                .ok_or_else(|| {
                    ArrayAssignmentError::General("array dimension exceeds INT4".into())
                })?,
        )
        .map_err(|_| ArrayAssignmentError::General("array dimension exceeds INT4".into()))?;
        elements
            .try_reserve(new_length.saturating_sub(elements.len()))
            .map_err(|error| {
                ArrayAssignmentError::General(format!("cannot expand array: {error}"))
            })?;
        elements.resize(new_length, Value::Null);
    }
    elements[position] = value;
    *array = SqlArray::new(
        vec![ArrayDimension {
            length: i32::try_from(elements.len()).map_err(|_| {
                ArrayAssignmentError::General("array dimension exceeds INT4".into())
            })?,
            lower_bound,
        }],
        elements,
    )
    .map_err(ArrayAssignmentError::General)?;
    Ok(())
}

/// Reject an assignment whose resulting dimension PostgreSQL would refuse (54000).
///
/// # Errors
/// Returns [`ArrayAssignmentError::TypeInput`] for an out-of-range dimension.
pub fn check_grown_bounds(lower: i32, upper: i32) -> Result<(), ArrayAssignmentError> {
    cassie_core::types::array_bounds::check_dimension_bounds(
        lower,
        i64::from(upper) - i64::from(lower) + 1,
    )
    .map_err(ArrayAssignmentError::TypeInput)
}

/// Assign the one-dimensional `replacement` over the inclusive `lower..=upper` slice.
///
/// # Errors
/// Returns [`ArrayAssignmentError`] for invalid dimensions, short replacements,
/// out-of-range bounds, or allocation failure while expanding the array.
pub fn set_array_slice(
    array: &mut SqlArray,
    lower: i32,
    upper: i32,
    replacement: &SqlArray,
) -> Result<(), ArrayAssignmentError> {
    if replacement.dimensions().len() > 1 {
        return Err(ArrayAssignmentError::General(
            "array slice replacement must be one-dimensional".into(),
        ));
    }
    if upper < lower {
        return Ok(());
    }
    let target_length = validate_slice_length(lower, upper, array.is_empty(), replacement.len())?;
    let (mut old_lower, mut old_length, mut elements) = if array.is_empty() {
        (1, 0_usize, Vec::new())
    } else {
        if array.dimensions().len() != 1 {
            return Err(ArrayAssignmentError::General(
                "array slice assignment requires a one-dimensional array".into(),
            ));
        }
        (
            array.dimensions()[0].lower_bound,
            usize::try_from(array.dimensions()[0].length).map_err(|_| {
                ArrayAssignmentError::General("array dimension out of range".into())
            })?,
            array.elements().to_vec(),
        )
    };
    if lower < old_lower {
        let prefix = usize::try_from(old_lower.checked_sub(lower).ok_or_else(|| {
            ArrayAssignmentError::General("array slice lower bound out of range".into())
        })?)
        .map_err(|_| {
            ArrayAssignmentError::General("array slice lower bound out of range".into())
        })?;
        let mut expanded = Vec::new();
        expanded
            .try_reserve(prefix.saturating_add(elements.len()))
            .map_err(|error| {
                ArrayAssignmentError::General(format!("cannot expand array slice: {error}"))
            })?;
        expanded.resize(prefix, Value::Null);
        expanded.append(&mut elements);
        elements = expanded;
        old_length = old_length
            .checked_add(prefix)
            .ok_or_else(|| ArrayAssignmentError::General("array dimension exceeds INT4".into()))?;
        old_lower = lower;
    }
    let old_upper = old_lower
        .checked_add(
            i32::try_from(old_length).map_err(|_| {
                ArrayAssignmentError::General("array dimension exceeds INT4".into())
            })?,
        )
        .and_then(|exclusive| exclusive.checked_sub(1))
        .ok_or_else(|| ArrayAssignmentError::General("array upper bound exceeds INT4".into()))?;
    check_grown_bounds(old_lower, old_upper.max(upper))?;
    if upper > old_upper {
        let extra = usize::try_from(upper.checked_sub(old_upper).ok_or_else(|| {
            ArrayAssignmentError::General("array slice upper bound out of range".into())
        })?)
        .map_err(|_| {
            ArrayAssignmentError::General("array slice upper bound out of range".into())
        })?;
        elements.try_reserve(extra).map_err(|error| {
            ArrayAssignmentError::General(format!("cannot expand array slice: {error}"))
        })?;
        let new_length = elements
            .len()
            .checked_add(extra)
            .ok_or_else(|| ArrayAssignmentError::General("array dimension exceeds INT4".into()))?;
        elements.resize(new_length, Value::Null);
    }
    let start = usize::try_from(lower.checked_sub(old_lower).ok_or_else(|| {
        ArrayAssignmentError::General("array slice lower bound out of range".into())
    })?)
    .map_err(|_| ArrayAssignmentError::General("array slice lower bound out of range".into()))?;
    let end = usize::try_from(
        upper
            .checked_sub(old_lower)
            .and_then(|relative| relative.checked_add(1))
            .ok_or_else(|| {
                ArrayAssignmentError::General("array slice upper bound out of range".into())
            })?,
    )
    .map_err(|_| ArrayAssignmentError::General("array slice upper bound out of range".into()))?;
    elements[start..end].clone_from_slice(&replacement.elements()[..target_length]);
    *array = SqlArray::new(
        vec![ArrayDimension {
            length: i32::try_from(elements.len()).map_err(|_| {
                ArrayAssignmentError::General("array dimension exceeds INT4".into())
            })?,
            lower_bound: old_lower,
        }],
        elements,
    )
    .map_err(ArrayAssignmentError::General)?;
    Ok(())
}

/// Validate a slice's length against the replacement and return the slice length.
///
/// # Errors
/// Returns [`ArrayAssignmentError`] when the slice length overflows, an empty
/// target has a mismatched replacement, or the replacement is too small.
pub fn validate_slice_length(
    lower: i32,
    upper: i32,
    target_is_empty: bool,
    replacement_length: usize,
) -> Result<usize, ArrayAssignmentError> {
    let target_length = upper
        .checked_sub(lower)
        .and_then(|length| length.checked_add(1))
        .and_then(|length| usize::try_from(length).ok())
        .ok_or_else(|| {
            ArrayAssignmentError::General("array slice length is out of range".into())
        })?;
    if target_is_empty && replacement_length != target_length {
        return Err(ArrayAssignmentError::General(
            "array slice assignment dimensions do not match".into(),
        ));
    }
    if replacement_length < target_length {
        return Err(ArrayAssignmentError::SourceArrayTooSmall);
    }
    Ok(target_length)
}
