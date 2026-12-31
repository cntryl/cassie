use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;

use super::super::super::{
    readers,
    response_buffer::{buffered, RESPONSE_BUFFER_BYTES},
    transactions, writers,
};
use super::super::{dispatch_message, ExtendedQueryError, FrontendMessage, SessionState};
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;

const EXECUTE_FIRST: &[u8] = b"E\0\0\0\x0aa\0\0\0\0\0";
const EXECUTE_SECOND: &[u8] = b"E\0\0\0\x0ab\0\0\0\0\0";
const EXECUTE_THIRD: &[u8] = b"E\0\0\0\x0ac\0\0\0\0\0";
const EXECUTE_PAGE: &[u8] = b"E\0\0\0\x0aa\0\0\0\0\x02";
const FLUSH: &[u8] = b"H\0\0\0\x04";
const SYNC: &[u8] = b"S\0\0\0\x04";
const ROW_ONE: &[u8] = b"D\0\0\0\x0b\0\x01\0\0\0\x011";
const ROW_TWO: &[u8] = b"D\0\0\0\x0b\0\x01\0\0\0\x012";
const ROW_THREE: &[u8] = b"D\0\0\0\x0b\0\x01\0\0\0\x013";
const COMPLETE_THREE: &[u8] = b"C\0\0\0\x0dSELECT 3\0";
const COMPLETE_ONE: &[u8] = b"C\0\0\0\x0dSELECT 1\0";
const SUSPENDED: &[u8] = b"s\0\0\0\x04";
const READY: &[u8] = b"Z\0\0\0\x05I";
const ORDERED_READ: &str = "SELECT id FROM buffer_rows ORDER BY id";

/// Refs #1864
#[test]
fn should_flush_the_rows_of_each_fresh_execute_once() {
    test_runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::prepare(ORDERED_READ, &["a", "b", "c"]).await;
        let mut writer = buffered(Transport::default());
        let rows = [ROW_ONE, ROW_TWO, ROW_THREE].concat();
        let expected = [rows.as_slice(), COMPLETE_THREE].concat();

        // Act
        fixture
            .send(&mut writer, EXECUTE_FIRST)
            .await
            .expect("first Execute");
        fixture
            .send(&mut writer, EXECUTE_SECOND)
            .await
            .expect("second Execute");
        let before_flush = (writer.get_ref().writes, writer.get_ref().flushes);
        let execute_bytes = writer.get_ref().bytes.clone();
        fixture.send(&mut writer, FLUSH).await.expect("Flush");
        let flushed = writer.get_ref().bytes.clone();
        let at_flush = (writer.get_ref().writes, writer.get_ref().flushes);
        fixture
            .send(&mut writer, EXECUTE_THIRD)
            .await
            .expect("third Execute");
        let before_sync = (writer.get_ref().writes, writer.get_ref().flushes);
        fixture.send(&mut writer, SYNC).await.expect("Sync");

        // Assert
        assert_eq!(before_flush, (2, 2));
        assert_eq!(
            execute_bytes,
            [expected.as_slice(), rows.as_slice()].concat()
        );
        assert_eq!(at_flush, (3, 3));
        assert_eq!(before_sync, (4, 4));
        assert_eq!(flushed, [expected.as_slice(), expected.as_slice()].concat());
        assert_eq!(
            writer.get_ref().bytes,
            [flushed.as_slice(), expected.as_slice(), READY].concat()
        );
    });
}

/// Refs #1864
#[test]
fn should_flush_each_row_on_a_positive_page_resume() {
    test_runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::prepare(ORDERED_READ, &["a"]).await;
        let mut writer = buffered(Transport::default());

        // Act
        fixture
            .send(&mut writer, EXECUTE_PAGE)
            .await
            .expect("first page");
        let after_page = writer.get_ref().flushes;
        fixture
            .send(&mut writer, EXECUTE_FIRST)
            .await
            .expect("unlimited resume");
        let after_resume = writer.get_ref().flushes;
        fixture.send(&mut writer, SYNC).await.expect("Sync");

        // Assert
        assert_eq!(after_page, 2);
        assert_eq!(after_resume, 3);
        assert_eq!(
            writer.get_ref().bytes,
            [ROW_ONE, ROW_TWO, SUSPENDED, ROW_THREE, COMPLETE_ONE, READY].concat()
        );
    });
}

/// Refs #1864
#[test]
fn should_propagate_a_buffered_row_write_failure_from_execute() {
    test_runtime().block_on(async {
        // Arrange
        let rows = [ROW_ONE, ROW_TWO, ROW_THREE].concat();
        for bytes_before_error in [0, 7] {
            let mut fixture = Fixture::prepare(ORDERED_READ, &["a"]).await;
            let mut writer = buffered(Transport {
                bytes_before_error: Some(bytes_before_error),
                ..Transport::default()
            });

            // Act
            let error = fixture
                .send(&mut writer, EXECUTE_FIRST)
                .await
                .expect_err("broken transport during Execute");

            // Assert
            let transport = writer.get_ref();
            assert_eq!(transport.writes, 1 + usize::from(bytes_before_error > 0));
            assert_eq!(transport.flushes, 0);
            assert_eq!(transport.bytes.as_slice(), &rows[..bytes_before_error]);
            assert!(error.record_protocol_error);
            assert!(error
                .pg_error
                .message
                .starts_with("failed to write pgwire response:"));
        }
    });
}

/// Refs #1864
#[test]
fn should_flush_once_when_fresh_rows_cross_the_response_buffer_capacity() {
    test_runtime().block_on(async {
        // Arrange
        let sql = "SELECT repeat('x', 2800) FROM buffer_rows";
        let mut fixture = Fixture::prepare(sql, &["a"]).await;
        let mut writer = buffered(Transport::default());
        let payload = vec![b'x'; 2800];
        let row = [
            b"D\0\0\x0a\xfa\0\x01\0\0\x0a\xf0".as_slice(),
            payload.as_slice(),
        ]
        .concat();
        assert!(row.len() * 2 <= RESPONSE_BUFFER_BYTES);
        assert!(row.len() * 3 > RESPONSE_BUFFER_BYTES);

        // Act
        fixture
            .send(&mut writer, EXECUTE_FIRST)
            .await
            .expect("rollover Execute");

        // Assert
        assert_eq!(writer.get_ref().writes, 2, "rollover and checked drain");
        assert_eq!(writer.get_ref().flushes, 1);
        assert_eq!(writer.get_ref().bytes, [row.as_slice(); 3].concat());
        assert_eq!(writer.buffer(), COMPLETE_THREE);
    });
}

/// Refs #1864
#[test]
fn should_keep_row_flushes_on_a_retained_streaming_cursor() {
    test_runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::prepare("SELECT id FROM buffer_rows", &["a"]).await;
        let mut writer = buffered(Transport::default());

        // Act
        fixture
            .send(&mut writer, EXECUTE_PAGE)
            .await
            .expect("cursor page");
        let streaming = fixture.state.portals["a"]
            .suspended
            .as_ref()
            .expect("retained page")
            .streaming;
        let after_page = writer.get_ref().flushes;
        fixture
            .send(&mut writer, EXECUTE_FIRST)
            .await
            .expect("unlimited cursor resume");
        let after_resume = writer.get_ref().flushes;
        fixture.send(&mut writer, SYNC).await.expect("Sync");

        // Assert
        assert!(streaming);
        assert_eq!(after_page, 2);
        assert_eq!(after_resume, 3);
        let (first, remaining) = writer.get_ref().bytes.split_at(ROW_ONE.len());
        let (second, remaining) = remaining.split_at(ROW_TWO.len());
        let remaining = remaining.strip_prefix(SUSPENDED).expect("page suspension");
        let (third, terminal) = remaining.split_at(ROW_THREE.len());
        let mut rows = [first, second, third];
        rows.sort_unstable();
        assert_eq!(rows, [ROW_ONE, ROW_TWO, ROW_THREE]);
        assert_eq!(terminal, [COMPLETE_ONE, READY].concat().as_slice());
    });
}

/// Refs #1864
#[test]
fn should_cancel_a_fresh_execute_before_its_completion() {
    test_runtime().block_on(async {
        // Arrange
        let mut fixture = Fixture::prepare(ORDERED_READ, &["a"]).await;
        let backend = fixture
            .state
            .backend_registration
            .as_ref()
            .expect("backend");
        let (pid, key) = (backend.process_id(), backend.secret_key().clone());
        let runtime = Arc::clone(fixture.cassie.runtime());
        let mut writer = buffered(Transport {
            cancel_after_write: Some(Box::new(move || runtime.cancel_pgwire_backend(pid, &key))),
            ..Transport::default()
        });

        // Act
        let error = fixture
            .send(&mut writer, EXECUTE_FIRST)
            .await
            .expect_err("canceled row delivery");

        // Assert
        assert!(writer.get_ref().canceled);
        assert_eq!(
            writer.get_ref().bytes,
            [ROW_ONE, ROW_TWO, ROW_THREE].concat()
        );
        assert_eq!(writer.get_ref().flushes, 1);
        assert_eq!(writer.buffer(), &[] as &[u8]);
        assert_eq!(error.pg_error.code, "57014");
    });
}

fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
}

struct Fixture {
    cassie: Arc<Cassie>,
    session: CassieSession,
    state: SessionState,
}

impl Fixture {
    async fn prepare(sql: &str, portals: &[&str]) -> Self {
        let config = CassieRuntimeConfig::default();
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory fixture"));
        cassie.startup().expect("start fixture");
        let session = cassie.create_session("root", None);
        cassie
            .execute_sql(&session, "CREATE TABLE buffer_rows (id INT)", vec![])
            .expect("table");
        cassie
            .execute_sql(
                &session,
                "INSERT INTO buffer_rows VALUES (1), (2), (3)",
                vec![],
            )
            .expect("rows");
        let mut state = SessionState::new(&cassie.runtime().limits());
        state.backend_registration = Some(cassie.runtime().register_pgwire_backend());
        let mut sink = tokio::io::sink();
        state.parameter_statuses = writers::write_parameter_statuses(&mut sink, &session)
            .await
            .expect("startup statuses");
        let mut fixture = Self {
            cassie,
            session,
            state,
        };
        fixture
            .dispatch(
                &mut sink,
                FrontendMessage::Parse {
                    name: "buffer_rows".to_owned(),
                    query: sql.to_owned(),
                    parameter_type_oids: Vec::new(),
                },
            )
            .await
            .expect("Parse");
        for portal in portals {
            fixture
                .dispatch(
                    &mut sink,
                    FrontendMessage::Bind {
                        portal: (*portal).to_owned(),
                        statement: "buffer_rows".to_owned(),
                        parameter_formats: Vec::new(),
                        parameters: Vec::new(),
                        result_formats: Vec::new(),
                    },
                )
                .await
                .expect("Bind");
        }
        fixture
    }

    async fn send(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
        frame: &[u8],
    ) -> Result<(), ExtendedQueryError> {
        let (&tag, mut body) = frame.split_first().expect("frontend frame");
        let message = readers::read_frontend_message_after_tag(&mut body, tag)
            .await
            .expect("decode frontend frame");
        assert_eq!(body, &[] as &[u8]);
        self.dispatch(writer, message).await
    }

    async fn dispatch(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
        message: FrontendMessage,
    ) -> Result<(), ExtendedQueryError> {
        let session = self.session.with_new_wire_operation();
        if !matches!(&message, FrontendMessage::Execute { .. }) {
            transactions::capture_protocol_owner(&session).await;
        }
        Box::pin(dispatch_message(
            Arc::clone(&self.cassie),
            self.cassie.runtime(),
            writer,
            &mut self.state,
            &session,
            (message, None, None),
        ))
        .await
        .map(|_| ())
    }
}

#[derive(Default)]
struct Transport {
    bytes: Vec<u8>,
    writes: usize,
    flushes: usize,
    bytes_before_error: Option<usize>,
    cancel_after_write: Option<Box<dyn FnOnce() -> bool>>,
    canceled: bool,
}

impl AsyncWrite for Transport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.writes += 1;
        let len = if let Some(remaining) = &mut self.bytes_before_error {
            if *remaining == 0 {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            let len = bytes.len().min(*remaining);
            *remaining -= len;
            len
        } else {
            bytes.len()
        };
        self.bytes.extend_from_slice(&bytes[..len]);
        if let Some(cancel) = self.cancel_after_write.take() {
            self.canceled = cancel();
        }
        Poll::Ready(Ok(len))
    }

    fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flushes += 1;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
