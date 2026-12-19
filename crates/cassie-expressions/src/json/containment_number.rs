//! Checked equality of validated finite JSON number tokens.
use cassie_runtime::accounted::{json_arena::raw_number, Accounted};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

#[derive(Debug)]
pub enum NumberError {
    Overflow,
    Control(CassieError),
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static CANCEL_AFTER_FORMAT: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
    static CANCEL_AFTER_COMPARE: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

/// Cancels the query after the next number token is formatted (test hook).
#[cfg(any(test, feature = "test-hooks"))]
pub fn cancel_after_number_format_once(handle: cassie_runtime::controls::QueryCancellationHandle) {
    CANCEL_AFTER_FORMAT.with(|slot| *slot.borrow_mut() = Some(handle));
}

/// Cancels the query after the next number chunk comparison (test hook).
#[cfg(any(test, feature = "test-hooks"))]
pub fn cancel_after_number_compare_once(handle: cassie_runtime::controls::QueryCancellationHandle) {
    CANCEL_AFTER_COMPARE.with(|slot| *slot.borrow_mut() = Some(handle));
}

/// Compares two validated finite JSON number tokens for numeric equality.
///
/// # Errors
///
/// Returns the cancellation, resource or numeric-format error raised while normalizing a token.
pub fn equal(
    candidate: &str,
    required: &str,
    controls: &QueryExecutionControls,
) -> Result<bool, NumberError> {
    let candidate = format(candidate, controls)?;
    let required = format(required, controls)?;
    let left = normalized(candidate.get().as_bytes(), controls)?;
    let right = normalized(required.get().as_bytes(), controls)?;
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left.chunks(1024).zip(right.chunks(1024)) {
        controls
            .check_interruption()
            .map_err(NumberError::Control)?;
        let equal = left == right;
        #[cfg(any(test, feature = "test-hooks"))]
        CANCEL_AFTER_COMPARE.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
        controls
            .check_interruption()
            .map_err(NumberError::Control)?;
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn format(
    token: &str,
    controls: &QueryExecutionControls,
) -> Result<Accounted<String>, NumberError> {
    #[cfg(not(any(test, feature = "test-hooks")))]
    let result = raw_number::format(token, controls);
    #[cfg(any(test, feature = "test-hooks"))]
    let result = raw_number::format_observing(token, controls, || {
        CANCEL_AFTER_FORMAT.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
    });
    result.map_err(|error| match error {
        raw_number::RawNumberError::Overflow => NumberError::Overflow,
        raw_number::RawNumberError::Control(error) => NumberError::Control(error),
    })
}

fn normalized<'a>(
    text: &'a [u8],
    controls: &QueryExecutionControls,
) -> Result<&'a [u8], NumberError> {
    let mut dot = None;
    for (index, chunk) in text.chunks(1024).enumerate() {
        controls
            .check_interruption()
            .map_err(NumberError::Control)?;
        if let Some(offset) = chunk.iter().position(|byte| *byte == b'.') {
            dot = Some(index * 1024 + offset);
            break;
        }
    }
    let Some(dot) = dot else {
        return Ok(text);
    };
    let mut end = text.len();
    while end > dot + 1 {
        controls
            .check_interruption()
            .map_err(NumberError::Control)?;
        let start = end.saturating_sub(1024).max(dot + 1);
        let chunk = &text[start..end];
        let zeros = chunk.iter().rev().take_while(|byte| **byte == b'0').count();
        end -= zeros;
        if zeros < chunk.len() {
            break;
        }
    }
    if end == dot + 1 {
        end = dot;
    }
    Ok(&text[..end])
}
