//! Body and decode admission follows the HTTP bytes across blocking dispatch.
use std::error::Error;
use std::mem::size_of;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::{body::Body, Method, Request, StatusCode};

use super::{Cassie, RestBytes, MAX_REST_BODY_BYTES, REST_BODY_IDLE_TIMEOUT, REST_REQUEST_TIMEOUT};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "request_body_tests.rs"]
mod tests;

#[derive(Debug)]
pub(super) enum RestBodyReadError {
    TimedOut,
    TooLarge,
    Invalid(String),
    Resource(CassieError),
}

struct OwnedRestInput {
    bytes: Vec<u8>,
    memory: QueryMemoryReservation,
}

impl AsRef<[u8]> for OwnedRestInput {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

pub(super) async fn read_request_body<B>(
    request: Request<B>,
    cassie: &Arc<Cassie>,
    method: &Method,
    path: &str,
    started_at: Instant,
) -> Result<RestBytes, (StatusCode, String)>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    let controls = cassie.runtime().query_controls(started_at);
    let body = tokio::time::timeout(
        REST_REQUEST_TIMEOUT,
        collect_request_body(request.into_body(), REST_BODY_IDLE_TIMEOUT, &controls),
    )
    .await
    .unwrap_or(Err(RestBodyReadError::TimedOut));
    match body {
        Ok(body) => Ok(body),
        Err(RestBodyReadError::TimedOut) => Err((
            StatusCode::REQUEST_TIMEOUT,
            "request body idle timeout".to_string(),
        )),
        Err(RestBodyReadError::TooLarge) => Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("request body exceeds {MAX_REST_BODY_BYTES} bytes"),
        )),
        Err(RestBodyReadError::Invalid(message)) => {
            cassie.runtime().record_rest_request(
                method.as_str(),
                path,
                StatusCode::BAD_REQUEST.as_u16(),
                started_at.elapsed(),
            );
            Err((StatusCode::BAD_REQUEST, message))
        }
        Err(RestBodyReadError::Resource(error)) => {
            Err((StatusCode::BAD_REQUEST, error.to_string()))
        }
    }
}

pub(super) async fn collect_request_body<B>(
    body: B,
    idle_timeout: Duration,
    controls: &QueryExecutionControls,
) -> Result<RestBytes, RestBodyReadError>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    let mut body = Limited::new(body, MAX_REST_BODY_BYTES);
    let memory = controls
        .reserve_query_memory(0)
        .map_err(RestBodyReadError::Resource)?;
    let mut pending = Ok(OwnedRestInput {
        bytes: Vec::new(),
        memory,
    });
    loop {
        let frame = tokio::time::timeout(idle_timeout, body.frame())
            .await
            .map_err(|_| RestBodyReadError::TimedOut)?;
        let Some(frame) = frame else { break };
        let frame = match frame {
            Ok(frame) => frame,
            Err(error) if error.downcast_ref::<LengthLimitError>().is_some() => {
                pending = Err(RestBodyReadError::TooLarge);
                continue;
            }
            Err(error) => return Err(RestBodyReadError::Invalid(error.to_string())),
        };
        if let (Ok(data), Ok(input)) = (frame.into_data(), pending.as_mut()) {
            if let Err(error) = append(input, &data) {
                // Keep reading the HTTP body in order, including a later explicit
                // size-limit violation, without retaining any rejected bytes.
                pending = Err(RestBodyReadError::Resource(error));
            }
        }
    }
    let mut input = pending?;
    if input.bytes.is_empty() {
        return Ok(Bytes::new());
    }
    let decode = json_decode_budget(&input.bytes).map_err(RestBodyReadError::Resource)?;
    input
        .memory
        .try_grow(
            add(decode, size_of::<OwnedRestInput>() + 2 * size_of::<usize>())
                .map_err(RestBodyReadError::Resource)?,
        )
        .map_err(RestBodyReadError::Resource)?;
    Ok(Bytes::from_owner(input))
}

fn append(input: &mut OwnedRestInput, data: &[u8]) -> Result<(), CassieError> {
    let _frame_memory = input.memory.try_sibling(data.len())?;
    grow_vec(&mut input.bytes, data.len(), &mut input.memory)?;
    input.bytes.extend_from_slice(data);
    Ok(())
}

/// Retain the conservative JSON decode workspace with the body. Literal
/// interiors only produce text/escape scratch, while punctuation and unquoted
/// tokens can allocate collection nodes or owned numeric representations.
fn json_decode_budget(bytes: &[u8]) -> Result<usize, CassieError> {
    let mut structural = 0;
    let mut text = 0;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if in_string && (escaped || *byte != b'"') {
            escaped = !escaped && *byte == b'\\';
            text += 1;
        } else if *byte == b'"' {
            in_string = !in_string;
            structural += 1;
        } else if !byte.is_ascii_whitespace() {
            structural += 1;
        }
    }
    add(
        cassie_runtime::accounted::json::serialized_decode_bytes(structural)?,
        mul(text, 4)?,
    )
}
