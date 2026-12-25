//! Controlled compact serialization for JSON scalar column/parameter leaves.
use super::{
    local_argument_ref, scalar_from_value, EvalContext, QueryError, RowAccess, ScalarValue,
};
use crate::types::{DataType, Value};
use cassie_runtime::accounted::compact_json;
#[cfg(test)]
use cassie_runtime::accounted::compact_json::Progress;
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "json_scalar_leaf_tests.rs"]
mod tests;

#[cfg(test)]
thread_local! {
    static CANCEL_COPY: std::cell::RefCell<Option<(cassie_runtime::controls::QueryCancellationHandle, usize)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn cancel_copy_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
    number: usize,
) {
    CANCEL_COPY.with(|slot| *slot.borrow_mut() = Some((handle, number)));
}

#[cfg(test)]
pub(crate) fn clear_copy_cancellation() {
    CANCEL_COPY.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(test)]
thread_local! {
    static DOCUMENT_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How often this thread has written a parsed document as text for an expression.
#[cfg(test)]
pub(super) fn document_copies() -> usize {
    DOCUMENT_COPIES.with(std::cell::Cell::get)
}

pub(super) fn from_column<R: RowAccess + ?Sized>(
    row: &R,
    name: &str,
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    if let Some(argument) = local_argument_ref(name, context.local_args) {
        return from_value(argument, context);
    }
    match row.get(name) {
        // Derived projections can keep document text with a separate JSONB type.
        Some(Value::String(document)) if row.column_type(name).is_some_and(DataType::is_json) => {
            Ok(ScalarValue::Json(document.clone()))
        }
        Some(value) => from_value(value, context),
        None => Ok(ScalarValue::Null),
    }
}

/// The result of a function that returns a JSON document.
pub(super) fn from_function(
    value: Value,
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    match value {
        Value::String(document) => Ok(ScalarValue::Json(document)),
        value => super::json_concat::into_json_document(from_value(&value, context)?),
    }
}

pub(super) fn from_value(
    value: &Value,
    context: EvalContext<'_>,
) -> Result<ScalarValue, QueryError> {
    #[cfg(test)]
    if matches!(value, Value::Json(_)) {
        DOCUMENT_COPIES.with(|copies| copies.set(copies.get() + 1));
    }
    let controls = context.controls.or_else(|| {
        context
            .session
            .and_then(crate::app::CassieSession::statement_execution_controls)
    });
    let (Value::Json(json), Some(owner), Some(controls)) =
        (value, context.deletion_memory, controls)
    else {
        return Ok(scalar_from_value(value));
    };
    if context
        .memory
        .is_some_and(|general| !std::ptr::eq(general, owner))
    {
        return Ok(scalar_from_value(value));
    }
    if !owner.belongs_to(controls) {
        return Err(CassieError::ResourceLimit(
            "JSON scalar owner uses a different query tracker".into(),
        )
        .into());
    }
    #[cfg(not(test))]
    let output = compact_json::serialize(json, controls)?;
    #[cfg(test)]
    let output = compact_json::serialize_observing(json, controls, progress)?;
    let (text, memory) = output.into_parts();
    if !memory.belongs_to(controls) {
        drop(text);
        drop(memory);
        return Err(CassieError::ResourceLimit(
            "JSON scalar output uses a different query tracker".into(),
        )
        .into());
    }
    owner.adopt(memory);
    Ok(ScalarValue::Json(text))
}

#[cfg(test)]
fn progress(progress: Progress) {
    if matches!(progress, Progress::Copy) {
        CANCEL_COPY.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some((handle, remaining)) = slot.as_mut() {
                *remaining -= 1;
                if *remaining == 0 {
                    handle.cancel();
                    *slot = None;
                }
            }
        });
    }
}
