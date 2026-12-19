//! Proven output-directory bound for controlled native ARRAY(Vector) keys.
use super::error::SortKeyError;
use cassie_core::request::accounted::retained::{add, mul};
use cassie_core::types::semantic::SemanticValue;
use cassie_core::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

/// Returns the admitted byte bound for an ARRAY(Vector) value, or `None` for other shapes.
///
/// # Errors
/// Returns the controls' interruption error or an accounting error on overflow.
pub fn bound(
    value: &Value,
    data_type: Option<&DataType>,
    controls: &QueryExecutionControls,
) -> Result<Option<usize>, CassieError> {
    let (Value::Array(array), Some(DataType::Array(element_type))) = (value, data_type) else {
        return Ok(None);
    };
    if !matches!(element_type.as_ref(), DataType::Vector(_)) {
        return Ok(None);
    }
    let mut bytes = add(
        mul(array.dimensions().len(), std::mem::size_of::<(i32, i32)>())?,
        mul(array.elements().len(), std::mem::size_of::<SemanticValue>())?,
    )?;
    for element in array.elements() {
        controls.check_interruption()?;
        match element {
            Value::Null => {}
            Value::Vector(vector) => {
                bytes = add(
                    bytes,
                    mul(vector.values.len(), std::mem::size_of::<SemanticValue>())?,
                )?;
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(bytes))
}

/// Builds the ARRAY(Vector) sort key, returning it with its retained bytes.
///
/// # Errors
/// Returns the query's interruption or budget error, or a [`SortKeyError`].
pub fn build<J, A, R>(
    value: &Value,
    controls: &QueryExecutionControls,
) -> Result<(SemanticValue<J, A, R>, usize), CassieError> {
    build_observing(value, controls, |_| {})
}

/// Builds the key like [`build`], reporting each copied vector component to `observe_component`.
///
/// # Errors
/// Returns the same errors as [`build`].
pub fn build_observing<J, A, R>(
    value: &Value,
    controls: &QueryExecutionControls,
    mut observe_component: impl FnMut(usize),
) -> Result<(SemanticValue<J, A, R>, usize), CassieError> {
    let Value::Array(array) = value else {
        return Err(invalid_shape().into());
    };
    let mut dimensions = Vec::new();
    reserve_exact(&mut dimensions, array.dimensions().len())?;
    for dimension in array.dimensions() {
        controls.check_interruption()?;
        dimensions.push((dimension.length, dimension.lower_bound));
    }
    let mut elements = Vec::new();
    reserve_exact(&mut elements, array.elements().len())?;
    let mut retained = add(
        mul(dimensions.capacity(), std::mem::size_of::<(i32, i32)>())?,
        mul(elements.capacity(), std::mem::size_of::<SemanticValue>())?,
    )?;
    for element in array.elements() {
        controls.check_interruption()?;
        match element {
            Value::Null => elements.push(SemanticValue::Null),
            Value::Vector(vector) => {
                let mut components = Vec::new();
                reserve_exact(&mut components, vector.values.len())?;
                retained = add(
                    retained,
                    mul(components.capacity(), std::mem::size_of::<SemanticValue>())?,
                )?;
                for (index, component) in vector.values.iter().enumerate() {
                    controls.check_interruption()?;
                    components.push(SemanticValue::from_value(&Value::Float64(f64::from(
                        *component,
                    ))));
                    observe_component(index);
                    controls.check_interruption()?;
                }
                elements.push(SemanticValue::Array(components));
            }
            _ => return Err(invalid_shape().into()),
        }
    }
    Ok((
        SemanticValue::SqlArray {
            dimensions,
            elements,
        },
        retained,
    ))
}

fn reserve_exact<T>(values: &mut Vec<T>, count: usize) -> Result<(), SortKeyError> {
    values
        .try_reserve_exact(count)
        .map_err(SortKeyError::Allocation)?;
    if values.capacity() > count {
        return Err(SortKeyError::ResourceLimit(
            "sort vector key exceeded its admitted directory".into(),
        ));
    }
    Ok(())
}

fn invalid_shape() -> SortKeyError {
    SortKeyError::Execution("invalid controlled vector-array key shape".into())
}
