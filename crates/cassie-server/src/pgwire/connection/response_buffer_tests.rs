use std::future::Future as _;
use std::io;
use std::pin::{pin, Pin};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use tokio::io::{AsyncWrite, AsyncWriteExt as _, BufReader};

use super::buffered;
use crate::config::CassieRuntimeLimits;
use crate::pgwire::connection::idle_timeout::{wait_for_next_message, IdleWait};
use crate::pgwire::connection::writers::{
    write_command_complete, write_copy_in_response, write_simple_query_result,
};
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;

#[test]
fn should_deliver_a_simple_query_response_in_one_write() {
    // Arrange
    let transport = Transport::default();
    let mut write_half = buffered(transport.clone());

    // Act
    runtime().block_on(async {
        write_simple_query_result(&mut write_half, rows())
            .await
            .unwrap();
        write_half.write_all(b"Z\0\0\0\x05I").await.unwrap();
        write_half.flush().await.unwrap();
    });

    // Assert
    let writes = transport.writes();
    assert_eq!(writes.len(), 1, "one write for the whole response");
    let tags: Vec<u8> = frames(&writes[0]).map(|frame| frame[0]).collect();
    assert_eq!(tags, b"TDDCZ");
}

#[test]
fn should_hold_completed_statements_until_a_flush() {
    // Arrange
    let transport = Transport::default();
    let mut write_half = buffered(transport.clone());

    // Act
    runtime().block_on(async {
        write_simple_query_result(&mut write_half, rows())
            .await
            .unwrap();
        write_command_complete(&mut write_half, "SET")
            .await
            .unwrap();
    });

    // Assert
    assert_eq!(transport.writes(), Vec::<Vec<u8>>::new());
}

#[test]
fn should_flush_a_copy_in_response_before_copy_data_arrives() {
    // Arrange
    let transport = Transport::default();
    let mut write_half = buffered(transport.clone());

    // Act
    runtime().block_on(async {
        write_copy_in_response(&mut write_half, 1, 0).await.unwrap();
    });

    // Assert
    let writes = transport.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0][0], b'G');
}

#[test]
fn should_flush_pending_output_before_waiting_for_input() {
    // Arrange
    let transport = Transport::default();
    let mut write_half = buffered(transport.clone());
    let (source, mut peer) = tokio::io::duplex(64);
    let mut reader = BufReader::with_capacity(1, source);

    // Act
    let (pending_while_idle, flushed_while_idle, next) = runtime().block_on(async {
        write_command_complete(&mut write_half, "SELECT 1")
            .await
            .unwrap();
        let mut wait = pin!(wait_for_next_message(&mut reader, &mut write_half, None));
        let first = std::future::poll_fn(|context| Poll::Ready(wait.as_mut().poll(context))).await;
        let flushed_while_idle = transport.writes();
        peer.write_all(b"Q").await.unwrap();
        (first.is_pending(), flushed_while_idle, wait.await)
    });

    // Assert
    assert!(pending_while_idle);
    assert_eq!(flushed_while_idle.len(), 1);
    assert_eq!(flushed_while_idle[0][0], b'C');
    assert!(matches!(next, IdleWait::Tag(b'Q')));
}

#[test]
fn should_keep_output_buffered_while_pipelined_input_is_readable() {
    // Arrange
    let transport = Transport::default();
    let mut write_half = buffered(transport.clone());
    let (source, mut peer) = tokio::io::duplex(64);
    let mut reader = BufReader::with_capacity(1, source);

    // Act
    let next = runtime().block_on(async {
        peer.write_all(b"S").await.unwrap();
        write_command_complete(&mut write_half, "SELECT 1")
            .await
            .unwrap();
        wait_for_next_message(&mut reader, &mut write_half, None).await
    });

    // Assert
    assert!(matches!(next, IdleWait::Tag(b'S')));
    assert_eq!(transport.writes(), Vec::<Vec<u8>>::new());
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn rows() -> QueryResult {
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut builder = QueryResult::try_builder(&controls).unwrap();
    builder
        .try_push_column(&ColumnMeta::from_data_type("value", &DataType::Text))
        .unwrap();
    for value in ["first", "second"] {
        builder
            .try_push_row(&[Value::String(value.into())])
            .unwrap();
    }
    builder.try_set_command("SELECT 2").unwrap();
    builder.finish().unwrap()
}

/// Splits concatenated backend frames: a tag byte, then a length that counts itself.
fn frames(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        let length = usize::try_from(u32::from_be_bytes(rest.get(1..5)?.try_into().ok()?)).ok()?;
        let (frame, tail) = rest.split_at(1 + length);
        rest = tail;
        Some(frame)
    })
}

/// Records each write that reaches the transport.
#[derive(Clone, Default)]
struct Transport(Arc<Mutex<Vec<Vec<u8>>>>);

impl Transport {
    fn writes(&self) -> Vec<Vec<u8>> {
        self.0.lock().unwrap().clone()
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0.lock().unwrap().push(bytes.to_vec());
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
