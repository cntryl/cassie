use super::{
    io, str, AsyncRead, AsyncReadExt, DescribeTarget, FrontendMessage, HandshakeError,
    PgwireReader, SocketReader, StartupFrame, StartupPacket, MAX_FRONTEND_MESSAGE_BYTES,
    MAX_STARTUP_MESSAGE_BYTES, MIN_STARTUP_MESSAGE_BYTES, PASSWORD_MESSAGE_TAG,
};
use crate::pgwire::connection::{CANCEL_REQUEST_CODE, PROTOCOL_MAJOR_3};
use crate::runtime::PgwireSecretKey;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::try_reserve_vec;
use std::collections::HashMap;
use std::mem::size_of;

#[derive(Debug)]
pub(super) enum FrontendReadError {
    Frame(HandshakeError),
    Memory { tag: u8, message: String },
}

impl From<HandshakeError> for FrontendReadError {
    fn from(error: HandshakeError) -> Self {
        Self::Frame(error)
    }
}

impl FrontendReadError {
    fn into_handshake(self) -> HandshakeError {
        match self {
            Self::Frame(error) => error,
            Self::Memory { message, .. } => HandshakeError::Oversize(message),
        }
    }
}

pub(super) async fn read_simple_query_message(
    reader: &mut (impl AsyncRead + Unpin),
    controls: &QueryExecutionControls,
) -> Result<(String, QueryMemoryReservation), HandshakeError> {
    if read_frontend_tag(reader).await? != b'Q' {
        return Err(HandshakeError::Invalid(
            "not a simple query message".to_string(),
        ));
    }
    let (mut payload, memory) = read_admitted_payload(reader, b'Q', controls)
        .await
        .map_err(FrontendReadError::into_handshake)?;
    let mut cursor = 0;
    read_null_terminated_str(&payload, &mut cursor)?;
    if cursor != payload.len() {
        return Err(HandshakeError::Invalid(
            "invalid simple query payload".to_string(),
        ));
    }

    payload.pop();
    let sql = String::from_utf8(payload).expect("query text already validated");
    Ok((sql, memory))
}

pub(super) async fn read_accounted_frontend_message(
    reader: &mut (impl AsyncRead + Unpin),
    controls: &QueryExecutionControls,
) -> Result<(FrontendMessage, Option<QueryMemoryReservation>), FrontendReadError> {
    let tag = read_frontend_tag(reader).await?;
    if matches!(tag, b'Q' | b'P' | b'B') {
        let (payload, raw_memory) = read_admitted_payload(reader, tag, controls).await?;
        let owner_bytes = if tag == b'P' {
            size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>()
        } else {
            0
        };
        let mut decoded = DecodeMemory {
            tag,
            reservation: Some(
                raw_memory
                    .try_sibling(owner_bytes)
                    .map_err(|error| resource_error(tag, error))?,
            ),
        };
        let message = decode_checked(tag, payload, &mut decoded)?;
        // Both buffers were live throughout decode. Only the decoded message survives.
        drop(raw_memory);
        return Ok((message, decoded.reservation));
    }
    read_frontend_message_after_tag(reader, tag)
        .await
        .map(|message| (message, None))
        .map_err(FrontendReadError::from)
}

async fn read_admitted_payload(
    reader: &mut (impl AsyncRead + Unpin),
    tag: u8,
    controls: &QueryExecutionControls,
) -> Result<(Vec<u8>, QueryMemoryReservation), FrontendReadError> {
    let payload_len = read_frontend_payload_len(reader).await?;
    let allocation = controls
        .reserve_query_memory(0)
        .and_then(|admission| try_reserve_vec::<u8>(payload_len, &admission));
    match allocation {
        Ok((mut payload, memory)) => {
            payload.resize(payload_len, 0);
            read_payload_bytes(reader, tag, &mut payload).await?;
            Ok((payload, memory))
        }
        Err(error) => {
            discard_bytes(reader, payload_len).await?;
            Err(resource_error(tag, error))
        }
    }
}

struct DecodeMemory {
    tag: u8,
    reservation: Option<QueryMemoryReservation>,
}

impl DecodeMemory {
    fn reserve<T>(&mut self, count: usize) -> Result<(), FrontendReadError> {
        if let Some(memory) = self.reservation.as_mut() {
            let bytes = cassie_runtime::memory::retained::mul(count, size_of::<T>())
                .map_err(|error| resource_error(self.tag, error))?;
            memory
                .try_grow(bytes)
                .map_err(|error| resource_error(self.tag, error))?;
        }
        Ok(())
    }

    fn string(&mut self, payload: &[u8], cursor: &mut usize) -> Result<String, FrontendReadError> {
        let text = read_null_terminated_str(payload, cursor)?;
        self.reserve::<u8>(text.len())?;
        Ok(text.to_owned())
    }
}

fn resource_error(tag: u8, error: cassie_runtime::CassieError) -> FrontendReadError {
    FrontendReadError::Memory {
        tag,
        message: match error {
            cassie_runtime::CassieError::ResourceLimit(message) => message,
            other => other.to_string(),
        },
    }
}

/// PostgreSQL's largest acceptable frontend message length (`MaxAllocSize`).
pub(super) const MAX_PROTOCOL_MESSAGE_BYTES: i64 = 0x3FFF_FFFF;

/// Validates a frame's declared length and returns its payload size.
///
/// A length below four or above PostgreSQL's limit is unrecoverable framing
/// corruption. A legitimate message above Cassie's own cap is discarded
/// through fixed scratch storage, leaving the stream aligned.
pub(super) async fn frame_payload_len(
    reader: &mut (impl AsyncRead + Unpin),
    declared: i32,
) -> Result<usize, HandshakeError> {
    if declared < 4 || i64::from(declared) > MAX_PROTOCOL_MESSAGE_BYTES {
        return Err(HandshakeError::Fatal("invalid message length".to_string()));
    }
    let size = usize::try_from(declared)
        .map_err(|_| HandshakeError::Fatal("invalid message length".to_string()))?;
    if size > MAX_FRONTEND_MESSAGE_BYTES {
        discard_bytes(reader, size - 4).await?;
        return Err(HandshakeError::Oversize(oversize_message(size)));
    }
    Ok(size - 4)
}

pub(super) fn oversize_message(size: usize) -> String {
    format!("frontend message of {size} bytes exceeds the {MAX_FRONTEND_MESSAGE_BYTES} byte limit")
}

/// Reads and drops `remaining` bytes in bounded chunks.
pub(super) async fn discard_bytes(
    reader: &mut (impl AsyncRead + Unpin),
    mut remaining: usize,
) -> Result<(), HandshakeError> {
    let mut scratch = Box::new([0u8; 8192]);
    while remaining != 0 {
        let chunk = remaining.min(scratch.len());
        reader
            .read_exact(&mut scratch[..chunk])
            .await
            .map_err(|_| HandshakeError::Closed)?;
        remaining -= chunk;
    }
    Ok(())
}

pub(super) async fn read_frontend_message(
    reader: &mut PgwireReader,
) -> Result<FrontendMessage, HandshakeError> {
    let tag = read_frontend_tag(reader).await?;
    read_frontend_message_after_tag(reader, tag).await
}

/// Reads one frontend tag with the cancel-safe `read` operation.
///
/// COPY cancellation may select against this read; frame length and payload
/// reads must finish after the tag has been consumed.
pub(super) async fn read_frontend_tag(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<u8, HandshakeError> {
    let mut tag = [0u8; 1];
    let bytes_read = reader.read(&mut tag).await.map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HandshakeError::Closed
        } else {
            HandshakeError::Invalid("failed to read frontend message tag".to_string())
        }
    })?;
    if bytes_read == 0 {
        return Err(HandshakeError::Closed);
    }
    #[cfg(test)]
    super::copy::cancellation_tests::signal_frontend_copy_tag_read(tag[0]);

    Ok(tag[0])
}

pub(super) async fn read_frontend_message_after_tag(
    reader: &mut (impl AsyncRead + Unpin),
    tag: u8,
) -> Result<FrontendMessage, HandshakeError> {
    let payload_len = read_frontend_payload_len(reader).await?;
    let mut payload = vec![0u8; payload_len];
    read_payload_bytes(reader, tag, &mut payload).await?;
    decode_checked(
        tag,
        payload,
        &mut DecodeMemory {
            tag,
            reservation: None,
        },
    )
    .map_err(FrontendReadError::into_handshake)
}

fn decode_checked(
    tag: u8,
    payload: Vec<u8>,
    memory: &mut DecodeMemory,
) -> Result<FrontendMessage, FrontendReadError> {
    let payload_len = payload.len();
    let (message, cursor) = decode_with_memory(tag, payload, memory)?;
    if cursor != payload_len {
        return Err(HandshakeError::Invalid("invalid frontend message payload".to_string()).into());
    }
    Ok(message)
}

async fn read_frontend_payload_len(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<usize, HandshakeError> {
    let mut length = [0u8; 4];
    reader.read_exact(&mut length).await.map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HandshakeError::Closed
        } else {
            HandshakeError::Invalid("failed to read frontend message length".to_string())
        }
    })?;
    frame_payload_len(reader, i32::from_be_bytes(length)).await
}

async fn read_payload_bytes(
    reader: &mut (impl AsyncRead + Unpin),
    tag: u8,
    payload: &mut [u8],
) -> Result<(), HandshakeError> {
    read_frontend_payload_bytes(reader, tag, payload)
        .await
        .map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                HandshakeError::Closed
            } else {
                HandshakeError::Invalid("failed to read frontend payload".to_string())
            }
        })
}

pub(super) async fn read_frontend_payload_bytes(
    reader: &mut (impl AsyncRead + Unpin),
    tag: u8,
    payload: &mut [u8],
) -> io::Result<()> {
    #[cfg(test)]
    {
        if tag == b'd' {
            let mut observer = FrontendPayloadReadObserver { reader, tag };
            observer.read_exact(payload).await?;
        } else {
            reader.read_exact(payload).await?;
        }
    }
    #[cfg(not(test))]
    {
        let _ = tag;
        reader.read_exact(payload).await?;
    }
    Ok(())
}

#[cfg(test)]
struct FrontendPayloadReadObserver<R> {
    reader: R,
    tag: u8,
}

#[cfg(test)]
impl<R: AsyncRead + Unpin> AsyncRead for FrontendPayloadReadObserver<R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let this = self.get_mut();
        let filled_before = buffer.filled().len();
        let result = std::pin::Pin::new(&mut this.reader).poll_read(context, buffer);
        if let std::task::Poll::Ready(Ok(())) = &result {
            let bytes_read = buffer.filled().len() - filled_before;
            if bytes_read > 0 {
                super::copy::cancellation_tests::signal_frontend_copy_payload_read(
                    this.tag, bytes_read,
                );
            }
        }
        result
    }
}

pub(super) fn decode_frontend_message(
    tag: u8,
    payload: Vec<u8>,
) -> Result<(FrontendMessage, usize), HandshakeError> {
    decode_with_memory(
        tag,
        payload,
        &mut DecodeMemory {
            tag,
            reservation: None,
        },
    )
    .map_err(FrontendReadError::into_handshake)
}

fn decode_with_memory(
    tag: u8,
    payload: Vec<u8>,
    memory: &mut DecodeMemory,
) -> Result<(FrontendMessage, usize), FrontendReadError> {
    let mut cursor = 0usize;
    let payload_len = payload.len();
    let message = match tag {
        b'P' => decode_parse_message(&payload, &mut cursor, memory)?,
        b'B' => decode_bind_message(&payload, &mut cursor, memory)?,
        b'D' => decode_describe_message(&payload, &mut cursor)?,
        b'E' => decode_execute_message(&payload, &mut cursor)?,
        b'S' => decode_empty_frontend_message(&payload, FrontendMessage::Sync, "sync")?,
        b'C' => decode_close_message(&payload, &mut cursor)?,
        b'd' => {
            cursor = payload_len;
            FrontendMessage::CopyData(payload)
        }
        b'c' => {
            cursor = payload_len;
            FrontendMessage::CopyDone
        }
        b'f' => {
            let message = read_null_terminated(&payload, &mut cursor)?;
            FrontendMessage::CopyFail(message)
        }
        b'F' => {
            cursor = payload_len;
            FrontendMessage::FunctionCall
        }
        b'H' => decode_empty_frontend_message(&payload, FrontendMessage::Flush, "flush")?,
        b'X' => decode_empty_frontend_message(&payload, FrontendMessage::Terminate, "terminate")?,
        // A simple Query arriving while the connection discards input until
        // Sync is valid PostgreSQL framing and is skipped.
        b'Q' => {
            cursor = payload_len;
            FrontendMessage::Unknown
        }
        _ => {
            return Err(
                HandshakeError::Fatal(format!("invalid frontend message type {tag}")).into(),
            );
        }
    };
    Ok((message, cursor))
}

fn decode_parse_message(
    payload: &[u8],
    cursor: &mut usize,
    memory: &mut DecodeMemory,
) -> Result<FrontendMessage, FrontendReadError> {
    let name = memory.string(payload, cursor)?;
    let query = memory.string(payload, cursor)?;
    let parameter_count = read_frontend_count(payload, cursor)?;
    ensure_count_fits_remaining(
        payload,
        *cursor,
        parameter_count,
        std::mem::size_of::<i32>(),
        "invalid parse parameter count",
    )?;
    memory.reserve::<i32>(parameter_count)?;
    let mut parameter_type_oids = Vec::with_capacity(parameter_count);
    for _ in 0..parameter_count {
        parameter_type_oids.push(read_frontend_i32(payload, cursor)?);
    }
    Ok(FrontendMessage::Parse {
        name,
        query,
        parameter_type_oids,
    })
}

fn decode_bind_message(
    payload: &[u8],
    cursor: &mut usize,
    memory: &mut DecodeMemory,
) -> Result<FrontendMessage, FrontendReadError> {
    let portal = memory.string(payload, cursor)?;
    let statement = memory.string(payload, cursor)?;
    let parameter_formats =
        read_bind_formats(payload, cursor, "invalid bind format count", memory)?;
    let parameters = read_bind_parameters(payload, cursor, memory)?;
    let result_formats = read_bind_formats(payload, cursor, "invalid result format count", memory)?;
    Ok(FrontendMessage::Bind {
        portal,
        statement,
        parameter_formats,
        parameters,
        result_formats,
    })
}

fn read_bind_formats(
    payload: &[u8],
    cursor: &mut usize,
    count_error: &str,
    memory: &mut DecodeMemory,
) -> Result<Vec<i16>, FrontendReadError> {
    let count = read_frontend_count(payload, cursor)?;
    ensure_count_fits_remaining(
        payload,
        *cursor,
        count,
        std::mem::size_of::<i16>(),
        count_error,
    )?;
    memory.reserve::<i16>(count)?;
    let mut formats = Vec::with_capacity(count);
    for _ in 0..count {
        formats.push(read_frontend_i16(payload, cursor)?);
    }
    Ok(formats)
}

fn read_bind_parameters(
    payload: &[u8],
    cursor: &mut usize,
    memory: &mut DecodeMemory,
) -> Result<Vec<Option<Vec<u8>>>, FrontendReadError> {
    let parameter_count = read_frontend_count(payload, cursor)?;
    ensure_count_fits_remaining(
        payload,
        *cursor,
        parameter_count,
        std::mem::size_of::<i32>(),
        "invalid bind parameter count",
    )?;
    memory.reserve::<Option<Vec<u8>>>(parameter_count)?;
    let mut parameters = Vec::with_capacity(parameter_count);
    for _ in 0..parameter_count {
        let value_len = read_frontend_i32(payload, cursor)?;
        if value_len == -1 {
            parameters.push(None);
            continue;
        }
        let value_len = usize::try_from(value_len)
            .map_err(|_| HandshakeError::Invalid("invalid bind parameter length".to_string()))?;
        let end = (*cursor)
            .checked_add(value_len)
            .ok_or_else(|| HandshakeError::Invalid("invalid bind payload".to_string()))?;
        let _ = payload
            .get(*cursor..end)
            .ok_or_else(|| HandshakeError::Invalid("invalid bind payload".to_string()))?;
        memory.reserve::<u8>(value_len)?;
        parameters.push(Some(payload[*cursor..end].to_vec()));
        *cursor = end;
    }
    Ok(parameters)
}

fn ensure_count_fits_remaining(
    payload: &[u8],
    cursor: usize,
    count: usize,
    minimum_item_bytes: usize,
    message: &str,
) -> Result<(), HandshakeError> {
    let minimum = count
        .checked_mul(minimum_item_bytes)
        .ok_or_else(|| HandshakeError::Invalid(message.to_string()))?;
    if payload.len().saturating_sub(cursor) < minimum {
        return Err(HandshakeError::Invalid(message.to_string()));
    }
    Ok(())
}

fn decode_describe_message(
    payload: &[u8],
    cursor: &mut usize,
) -> Result<FrontendMessage, HandshakeError> {
    let target = read_describe_or_close_target(payload, cursor, "describe")?;
    let name = read_null_terminated(payload, cursor)?;
    Ok(FrontendMessage::Describe { target, name })
}

fn decode_execute_message(
    payload: &[u8],
    cursor: &mut usize,
) -> Result<FrontendMessage, HandshakeError> {
    let portal = read_null_terminated(payload, cursor)?;
    let max_rows = read_frontend_i32(payload, cursor)?;
    // PostgreSQL treats every non-positive row limit as "fetch all rows".
    let max_rows = max_rows.max(0);
    Ok(FrontendMessage::Execute { portal, max_rows })
}

fn decode_close_message(
    payload: &[u8],
    cursor: &mut usize,
) -> Result<FrontendMessage, HandshakeError> {
    let target = read_describe_or_close_target(payload, cursor, "close")?;
    let name = read_null_terminated(payload, cursor)?;
    Ok(FrontendMessage::Close { target, name })
}

fn read_describe_or_close_target(
    payload: &[u8],
    cursor: &mut usize,
    message: &str,
) -> Result<DescribeTarget, HandshakeError> {
    match payload.get(*cursor).copied() {
        Some(b'S') => {
            *cursor += 1;
            Ok(DescribeTarget::Statement)
        }
        Some(b'P') => {
            *cursor += 1;
            Ok(DescribeTarget::Portal)
        }
        Some(other) => Err(HandshakeError::Invalid(format!(
            "unsupported {message} target '{}'",
            char::from(other)
        ))),
        None => Err(HandshakeError::Invalid(format!("missing {message} target"))),
    }
}

fn decode_empty_frontend_message(
    payload: &[u8],
    message: FrontendMessage,
    name: &str,
) -> Result<FrontendMessage, HandshakeError> {
    if !payload.is_empty() {
        return Err(HandshakeError::Invalid(format!(
            "{name} message should not contain a payload"
        )));
    }
    Ok(message)
}

/// Reads a count, which PostgreSQL takes as unsigned: up to 65,535 items.
fn read_frontend_count(payload: &[u8], cursor: &mut usize) -> Result<usize, HandshakeError> {
    let bits = read_frontend_i16(payload, cursor)?;
    Ok(usize::from(bits.cast_unsigned()))
}

pub(super) fn read_frontend_i16(payload: &[u8], cursor: &mut usize) -> Result<i16, HandshakeError> {
    let end = cursor
        .checked_add(2)
        .ok_or_else(|| HandshakeError::Invalid("invalid frontend payload".to_string()))?;
    let bytes: [u8; 2] = payload
        .get(*cursor..end)
        .ok_or_else(|| HandshakeError::Invalid("invalid frontend payload".to_string()))?
        .try_into()
        .map_err(|_| HandshakeError::Invalid("invalid frontend payload".to_string()))?;
    *cursor = end;
    Ok(i16::from_be_bytes(bytes))
}

pub(super) fn read_frontend_i32(payload: &[u8], cursor: &mut usize) -> Result<i32, HandshakeError> {
    let end = cursor
        .checked_add(4)
        .ok_or_else(|| HandshakeError::Invalid("invalid frontend payload".to_string()))?;
    let bytes: [u8; 4] = payload
        .get(*cursor..end)
        .ok_or_else(|| HandshakeError::Invalid("invalid frontend payload".to_string()))?
        .try_into()
        .map_err(|_| HandshakeError::Invalid("invalid frontend payload".to_string()))?;
    *cursor = end;
    Ok(i32::from_be_bytes(bytes))
}

pub(super) async fn read_startup_frame(
    reader: &mut SocketReader,
) -> Result<StartupFrame, HandshakeError> {
    let mut length = [0u8; 4];
    reader.read_exact(&mut length).await.map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HandshakeError::Closed
        } else {
            HandshakeError::Invalid("failed to read startup frame".to_string())
        }
    })?;

    let size = i32::from_be_bytes(length);
    if size < 0 {
        return Err(HandshakeError::Invalid(
            "negative startup frame size".to_string(),
        ));
    }
    let size = usize::try_from(size).map_err(|_| {
        HandshakeError::Invalid("startup frame size exceeds supported bounds".to_string())
    })?;

    // PostgreSQL drops a connection whose declared startup length cannot hold
    // a request code without answering it.
    if size < MIN_STARTUP_MESSAGE_BYTES {
        return Err(HandshakeError::Closed);
    }
    if size > MAX_STARTUP_MESSAGE_BYTES {
        return Err(HandshakeError::Invalid(
            "startup frame exceeds supported bounds".to_string(),
        ));
    }

    let mut payload = vec![0u8; size - 4];
    reader.read_exact(&mut payload).await.map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HandshakeError::Closed
        } else {
            HandshakeError::Invalid("failed to read startup payload".to_string())
        }
    })?;

    let code = i32::from_be_bytes(
        *payload
            .first_chunk::<4>()
            .ok_or_else(|| HandshakeError::Invalid("malformed startup frame".to_string()))?,
    );

    if code == CANCEL_REQUEST_CODE {
        // PostgreSQL closes a CancelRequest whose key is outside 4..=256 bytes
        // without answering it.
        let secret_key = payload
            .get(8..)
            .and_then(PgwireSecretKey::from_bytes)
            .ok_or(HandshakeError::Closed)?;
        let process_id = i32::from_be_bytes(
            payload[4..8]
                .try_into()
                .map_err(|_| HandshakeError::Invalid("malformed cancel request".to_string()))?,
        );
        return Ok(StartupFrame::CancelRequest {
            process_id,
            secret_key,
        });
    }

    let major = code >> 16;
    let minor = code & 0xFFFF;
    if major != PROTOCOL_MAJOR_3 {
        return Ok(StartupFrame::UnsupportedProtocol { major, minor });
    }

    let (parameters, protocol_options) = parse_startup_payload(&payload[4..])?;
    Ok(StartupFrame::Startup(StartupPacket {
        minor,
        parameters,
        protocol_options,
    }))
}

pub(super) async fn read_password_message(
    reader: &mut SocketReader,
    credential_limit: Option<usize>,
) -> Result<String, HandshakeError> {
    let mut header = [0u8; 5];
    reader.read_exact(&mut header).await.map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HandshakeError::Closed
        } else {
            HandshakeError::Invalid("failed to read password message header".to_string())
        }
    })?;
    if header[0] != PASSWORD_MESSAGE_TAG {
        return Err(HandshakeError::Invalid(
            "not a password message".to_string(),
        ));
    }

    let payload_len = i32::from_be_bytes(header[1..].try_into().unwrap_or([0u8; 4]));
    if payload_len < 4 {
        return Err(HandshakeError::Invalid(
            "invalid password frame length".to_string(),
        ));
    }
    let payload_len = usize::try_from(payload_len)
        .map_err(|_| HandshakeError::Invalid("invalid password frame length".to_string()))?;
    if payload_len > MAX_FRONTEND_MESSAGE_BYTES {
        return Err(HandshakeError::Invalid(
            "password frame exceeds supported bounds".to_string(),
        ));
    }
    let payload_len = payload_len - 4;
    if credential_limit.is_some_and(|limit| payload_len > limit.saturating_add(1)) {
        return Err(HandshakeError::Invalid(
            "credential exceeds supported bounds".into(),
        ));
    }
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload).await.map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            HandshakeError::Closed
        } else {
            HandshakeError::Invalid("failed to read password payload".to_string())
        }
    })?;

    let mut cursor = 0usize;
    let value = read_null_terminated(&payload, &mut cursor)?;
    if cursor != payload.len() {
        return Err(HandshakeError::Invalid(
            "invalid password payload".to_string(),
        ));
    }
    Ok(value)
}

pub(super) fn parse_startup_payload(
    payload: &[u8],
) -> Result<(HashMap<String, String>, Vec<String>), HandshakeError> {
    let mut cursor = 0usize;
    let mut parameters = HashMap::new();
    let mut protocol_options = Vec::new();
    while cursor < payload.len() {
        let key = read_startup_string(payload, &mut cursor)?;
        if key.is_empty() {
            if cursor == payload.len() {
                break;
            }
            return Err(HandshakeError::Invalid(
                "malformed startup payload: unexpected trailing data".to_string(),
            ));
        }

        let value = read_startup_string(payload, &mut cursor)?;
        if key.starts_with("_pq_.") {
            protocol_options.push(key.clone());
        }
        parameters.insert(key, value);
    }

    Ok((parameters, protocol_options))
}

fn read_startup_string(payload: &[u8], cursor: &mut usize) -> Result<String, HandshakeError> {
    read_null_terminated(payload, cursor).map_err(|error| match error {
        HandshakeError::InvalidEncoding(_) => {
            HandshakeError::Invalid("invalid UTF-8 in startup option".to_string())
        }
        other => other,
    })
}

pub(super) fn read_null_terminated(
    payload: &[u8],
    cursor: &mut usize,
) -> Result<String, HandshakeError> {
    read_null_terminated_str(payload, cursor).map(str::to_owned)
}

fn read_null_terminated_str<'a>(
    payload: &'a [u8],
    cursor: &mut usize,
) -> Result<&'a str, HandshakeError> {
    let remaining = payload
        .get(*cursor..)
        .ok_or_else(|| HandshakeError::Invalid("invalid payload cursor".to_string()))?;

    let end = remaining
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| HandshakeError::Invalid("missing null terminator".to_string()))?;

    let decoded = str::from_utf8(&remaining[..end])
        .map_err(|error| invalid_utf8_error(&remaining[..end], &error))?;

    *cursor += end + 1;
    Ok(decoded)
}

fn invalid_utf8_error(bytes: &[u8], error: &str::Utf8Error) -> HandshakeError {
    let start = error.valid_up_to();
    let length = error.error_len().unwrap_or(bytes.len() - start).max(1);
    let sequence = bytes[start..start + length]
        .iter()
        .map(|byte| format!("0x{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    HandshakeError::InvalidEncoding(format!(
        "invalid byte sequence for encoding \"UTF8\": {sequence}"
    ))
}

#[cfg(test)]
mod tests {
    use super::{decode_frontend_message, FrontendMessage};

    /// Refs #2833.
    #[test]
    fn should_decode_as_many_parameters_as_an_unsigned_count_holds() {
        // Arrange
        const MANY: usize = 65_535;
        let count = u16::MAX.to_be_bytes();
        let mut parse = b"s\0SELECT 1\0".to_vec();
        parse.extend_from_slice(&count);
        parse.extend(std::iter::repeat_n(23_i32.to_be_bytes(), MANY).flatten());
        let mut bind = b"\0s\0".to_vec();
        bind.extend_from_slice(&count);
        bind.extend(std::iter::repeat_n(1_i16.to_be_bytes(), MANY).flatten());
        bind.extend_from_slice(&count);
        bind.extend(std::iter::repeat_n((-1_i32).to_be_bytes(), MANY).flatten());
        bind.extend_from_slice(&0_i16.to_be_bytes());

        // Act
        let (parse, _) = decode_frontend_message(b'P', parse).expect("parse");
        let (bind, _) = decode_frontend_message(b'B', bind).expect("bind");

        // Assert
        assert!(matches!(
            parse,
            FrontendMessage::Parse { parameter_type_oids, .. } if parameter_type_oids.len() == MANY
        ));
        assert!(matches!(
            bind,
            FrontendMessage::Bind { parameter_formats, parameters, .. }
                if parameter_formats.len() == MANY && parameters.len() == MANY
        ));
    }

    #[test]
    fn should_reject_count_fields_that_exceed_the_remaining_frontend_payload() {
        // Arrange
        let mut parse = b"statement\0SELECT $1\0".to_vec();
        parse.extend_from_slice(&i16::MAX.to_be_bytes());
        let mut bind_formats = b"portal\0statement\0".to_vec();
        bind_formats.extend_from_slice(&i16::MAX.to_be_bytes());
        let mut bind_parameters = b"portal\0statement\0".to_vec();
        bind_parameters.extend_from_slice(&0_i16.to_be_bytes());
        bind_parameters.extend_from_slice(&i16::MAX.to_be_bytes());

        // Act
        let parse_error = decode_frontend_message(b'P', parse).expect_err("parse count");
        let format_error = decode_frontend_message(b'B', bind_formats).expect_err("format count");
        let parameter_error =
            decode_frontend_message(b'B', bind_parameters).expect_err("parameter count");

        // Assert
        assert!(matches!(
            parse_error,
            super::HandshakeError::Invalid(message) if message.contains("parameter count")
        ));
        assert!(matches!(
            format_error,
            super::HandshakeError::Invalid(message) if message.contains("format count")
        ));
        assert!(matches!(
            parameter_error,
            super::HandshakeError::Invalid(message) if message.contains("parameter count")
        ));
    }
}

#[cfg(test)]
#[path = "readers/request_memory_tests.rs"]
mod request_memory_tests;
