use std::io;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::AsyncWrite;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::pgwire::connection::frontend_input::{test_reader, DispatchAdmission};
use crate::pgwire::connection::state::SessionState;
use crate::shutdown::Shutdown;

/// Requests the shutdown with the first write, and fails the write after `accepted` bytes once.
struct Writer {
    shutdown: Arc<Shutdown>,
    accepted: usize,
    output: Vec<u8>,
}

impl AsyncWrite for Writer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.shutdown.request();
        if self.accepted == 0 {
            self.accepted = usize::MAX;
            return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
        }
        let written = bytes.len().min(self.accepted);
        self.accepted -= written;
        self.output.extend_from_slice(&bytes[..written]);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// What a client that sends `frame` receives when the server stops during the answer.
fn answer(frame: &[u8], accepted: usize) -> Vec<u8> {
    answer_with_shutdown(frame, accepted, false)
}

fn answer_with_shutdown(frame: &[u8], accepted: usize, stopping: bool) -> Vec<u8> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let config = CassieRuntimeConfig::default();
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("Cassie"));
        cassie.startup().expect("startup");
        let mut state = SessionState::for_runtime(cassie.runtime());
        state.backend_registration = Some(cassie.runtime().register_pgwire_backend());
        // Dispatch starts after the initial ParameterStatus frames have
        // already been sent during startup.
        let session = cassie.create_session("root", None);
        state.parameter_statuses =
            super::super::write_parameter_statuses(&mut tokio::io::sink(), &session)
                .await
                .expect("initial parameter statuses");
        state.session = Some(session);
        let shutdown = Arc::new(Shutdown::new());
        if stopping {
            shutdown.request();
        }
        let disconnected = AtomicBool::new(false);
        let admission = DispatchAdmission::new(&shutdown, &disconnected);
        let (mut reader, _peer) = test_reader(frame).await;
        let mut writer = Writer {
            shutdown: Arc::clone(&shutdown),
            accepted,
            output: Vec::new(),
        };
        let served =
            super::super::dispatch_session(&cassie, (&mut reader, &admission), &mut writer, state);
        tokio::time::timeout(Duration::from_secs(10), Box::pin(served))
            .await
            .expect("the session ends");
        writer.output
    })
}

fn tags(mut output: &[u8]) -> Vec<u8> {
    let mut tags = Vec::new();
    while let Some((&tag, rest)) = output.split_first() {
        let (length, rest) = rest.split_first_chunk::<4>().expect("frame length");
        let length = usize::try_from(i32::from_be_bytes(*length)).expect("positive length") - 4;
        let (_, rest) = rest.split_at(length);
        tags.push(tag);
        output = rest;
    }
    tags
}

fn errors(output: &[u8]) -> Vec<&[u8]> {
    ["C08P01", "C57P01"]
        .into_iter()
        .flat_map(|code| {
            output
                .windows(code.len())
                .filter(move |bytes| *bytes == code.as_bytes())
        })
        .collect()
}

#[test]
fn should_send_the_notice_after_a_complete_answer() {
    // Arrange
    let frame = b"Q\0\0\0\x0dSELECT 1\0";

    // Act
    let output = answer(frame, usize::MAX);

    // Assert
    assert_eq!(errors(&output), [b"C57P01"]);
}

#[test]
fn should_not_send_the_notice_into_an_unfinished_answer() {
    // Arrange
    let frame = b"Q\0\0\0\x0dSELECT 1\0";

    // Act
    let output = answer(frame, 10);

    // Assert
    assert_eq!(output.len(), 10);
}

#[test]
fn should_not_send_the_notice_after_another_fatal_error() {
    // Arrange
    let frame = b"Q\xff\xff\xff\xfb";

    // Act
    let output = answer(frame, usize::MAX);

    // Assert
    assert_eq!(errors(&output), [b"C08P01"]);
}

#[test]
fn should_acknowledge_only_the_completed_sync_before_shutdown() {
    // Arrange
    let frames = b"S\0\0\0\x04Q\0\0\0\x0dSELECT 1\0";

    // Act
    let output = answer_with_shutdown(frames, usize::MAX, true);

    // Assert
    assert_eq!(tags(&output), [b'Z', b'E']);
    assert_eq!(errors(&output), [b"C57P01"]);
}
