//! `COPY ... TO STDOUT`: runs the query and streams its rows as copy data.

use std::collections::HashMap;

use cassie_runtime::CassieError;

use super::super::blocking::prepare_pgwire_worker;
use super::super::writers::write_command_complete;
use super::super::{
    cassie_pg_error, run_pgwire_blocking, write_copy_data, write_copy_done,
    write_copy_out_response, write_ready_for_query, Arc, AsyncWrite, Cassie, CassieSession,
};
use super::request::{CopyTarget, CopyWireFormat};
use super::{output, write_copy_error, CopyRequest, SimpleCopyOutcome};

/// The query of a `COPY ... TO`, as text and as parsed.
pub(super) type CopySource = (String, Box<crate::sql::ast::QueryStatement>);

pub(super) async fn handle_simple_copy_to_stdout(
    cassie: Arc<Cassie>,
    session: CassieSession,
    request: CopyRequest,
    source: CopySource,
    parameter_statuses: &mut HashMap<String, String>,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    write_half: &mut (impl AsyncWrite + Unpin),
) -> SimpleCopyOutcome {
    let mut writer = CopyWriter {
        request: &request,
        started: false,
        binary_prefix: (request.format == CopyWireFormat::Binary).then(output::binary_header),
    };
    let count = match export(
        &cassie,
        &session,
        source,
        cancellation,
        &mut writer,
        write_half,
    )
    .await
    {
        Ok(count) => count,
        Err(ExportError::Disconnected) => return SimpleCopyOutcome::ConnectionClosed,
        Err(ExportError::Query(error)) => {
            return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await;
        }
    };
    if request.format == CopyWireFormat::Binary {
        // Without a row, the header and the trailer are one message.
        let mut end = writer.binary_prefix.unwrap_or_default();
        end.extend_from_slice(&output::binary_trailer());
        if write_copy_data(write_half, &end).await.is_err() {
            return SimpleCopyOutcome::ConnectionClosed;
        }
    }
    session.statement_completed(0);
    let command = format!("COPY {count}");
    if write_copy_done(write_half).await.is_err()
        || write_command_complete(write_half, &command).await.is_err()
        || super::super::writers::write_changed_parameter_statuses(
            write_half,
            &session,
            parameter_statuses,
        )
        .await
        .is_err()
        || write_ready_for_query(write_half, &session).await.is_err()
    {
        SimpleCopyOutcome::ConnectionClosed
    } else {
        SimpleCopyOutcome::Handled
    }
}

enum ExportError {
    Disconnected,
    Query(CassieError),
}

impl From<CassieError> for ExportError {
    fn from(error: CassieError) -> Self {
        Self::Query(error)
    }
}

struct CopyWriter<'a> {
    request: &'a CopyRequest,
    started: bool,
    binary_prefix: Option<Vec<u8>>,
}

impl CopyWriter<'_> {
    async fn write_page(
        &mut self,
        write_half: &mut (impl AsyncWrite + Unpin),
        result: &cassie_runtime::QueryResult,
        controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
    ) -> Result<(), ExportError> {
        let columns = result.columns();
        if !self.started {
            write_copy_out_response(
                write_half,
                columns.len(),
                output::response_format(self.request.format),
            )
            .await
            .map_err(|_| ExportError::Disconnected)?;
            if self.request.format != CopyWireFormat::Binary {
                if let Some(header) = output::encode_header(self.request, columns) {
                    write_copy_data(write_half, &header)
                        .await
                        .map_err(|_| ExportError::Disconnected)?;
                }
            }
            self.started = true;
        }
        for row in result.rows() {
            let encoded = output::encode_row(self.request, columns, row)?;
            let data = if let Some(mut prefix) = self.binary_prefix.take() {
                prefix.extend_from_slice(&encoded);
                prefix
            } else {
                encoded
            };
            // The encoded row and the backend frame are both alive during
            // the socket write. Keep their charge through backpressure.
            let _memory = controls
                .map(|controls| {
                    controls.reserve_query_memory(
                        data.capacity().saturating_add(data.len()).saturating_add(5),
                    )
                })
                .transpose()?;
            write_copy_data(write_half, &data)
                .await
                .map_err(|_| ExportError::Disconnected)?;
        }
        Ok(())
    }
}

async fn export(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    (query_sql, statement): CopySource,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    writer: &mut CopyWriter<'_>,
    write_half: &mut (impl AsyncWrite + Unpin),
) -> Result<usize, ExportError> {
    let admission = match cancellation.as_ref() {
        Some(cancellation) => {
            prepare_pgwire_worker(cassie, session, &statement, cancellation).await?
        }
        None => None,
    };
    let session = session.clone();
    let stream = matches!(writer.request.target, CopyTarget::Table { .. });
    let transfer_cancel = cancellation.clone();
    let (send, mut receive) = tokio::sync::mpsc::channel(1);
    let worker = run_pgwire_blocking(Arc::clone(cassie), "pgwire_copy_to_stdout", move |cassie| {
        if let Some(handle) = cancellation.as_ref().filter(|_| stream) {
            return cassie.execute_admitted_copy_stream(
                &session,
                &query_sql,
                (handle, admission),
                |controls, page| {
                    controls.check_interruption()?;
                    let (ack, written) = tokio::sync::oneshot::channel();
                    send.blocking_send((page, ack, controls.clone())).map_err(|_| CassieError::QueryCanceled)?;
                    tokio::runtime::Handle::current().block_on(async {
                        tokio::select! {
                            result = written => result.map_err(|_| CassieError::QueryCanceled),
                            () = handle.wait_canceled() => Err(CassieError::QueryCanceled),
                            () = wait_deadline(controls.deadline) => Err(CassieError::DeadlineExceeded),
                        }
                    })
                },
            ).map(|count| (count, None));
        }
        match cancellation.as_ref() {
            Some(cancellation) => {
                cassie.execute_admitted_copy_query(&session, &query_sql, (cancellation, admission))
            }
            None => cassie.execute_sql(&session, &query_sql, Vec::new()),
        }
        .map(|result| (result.row_count(), Some(result)))
    });
    let transfer = async {
        while let Some((page, ack, controls)) = receive.recv().await {
            let handle = transfer_cancel
                .as_ref()
                .expect("streaming COPY has a cancellation handle");
            // A partially written frame cannot be followed by an ErrorResponse.
            tokio::select! {
                biased;
                result = writer.write_page(write_half, &page, Some(&controls)) => result?,
                () = handle.wait_canceled() => return Err(ExportError::Disconnected),
                () = wait_deadline(controls.deadline) => return Err(ExportError::Disconnected),
            }
            drop(page);
            let _ = ack.send(());
        }
        Ok::<_, ExportError>(())
    };
    let (result, delivery) = tokio::join!(worker, transfer);
    delivery?;
    let (count, result) = result?;
    if let Some(result) = result {
        writer.write_page(write_half, &result, None).await?;
    }
    Ok(count)
}

async fn wait_deadline(deadline: Option<std::time::Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline.into()).await;
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeConfig;
    use cassie_runtime::controls::QueryCancellationHandle;
    use std::num::NonZeroUsize;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    #[derive(Clone, Copy)]
    enum Interruption {
        Cancel,
        Disconnect,
        Deadline,
    }

    fn blocked_export(interruption: Interruption) -> (u8, bool, bool, bool) {
        let mut config = CassieRuntimeConfig::default();
        config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(8 * 1024 * 1024);
        config.limits.query_timeout_ms = 30_000;
        let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
        cassie.startup().unwrap();
        let session = cassie.create_session("copy_out", None);
        for sql in ["CREATE TABLE t (id INT)", "INSERT INTO t VALUES (1), (2)"] {
            cassie.execute_sql(&session, sql, vec![]).unwrap();
        }
        let request = super::super::request::parse_copy_request("COPY t TO STDOUT")
            .unwrap()
            .unwrap();
        let sql = "SELECT id FROM t";
        let parsed = cassie
            .parse_statement_for_session(Some(&session), sql)
            .unwrap();
        let source = (sql.to_owned(), Box::new(parsed.statement));
        let mut writer = CopyWriter {
            request: &request,
            started: false,
            binary_prefix: None,
        };
        let (mut client, mut server) = tokio::io::duplex(1);
        let handle = QueryCancellationHandle::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let bytes = || {
            cassie.metrics()["query"]["shared_current_accounted_memory_bytes"]
                .as_u64()
                .unwrap()
        };
        let before = bytes();
        let (result, (tag, held)) = runtime.block_on(async {
            let copy = export(
                &cassie,
                &session,
                source,
                Some(handle.clone()),
                &mut writer,
                &mut server,
            );
            let interrupt = async {
                let tag = client.read_u8().await.unwrap();
                let held = bytes() > before;
                match interruption {
                    Interruption::Cancel => handle.cancel(),
                    Interruption::Disconnect => drop(client),
                    Interruption::Deadline => tokio::time::advance(Duration::from_secs(31)).await,
                }
                (tag, held)
            };
            tokio::time::timeout(Duration::from_secs(90), async {
                tokio::join!(copy, interrupt)
            })
            .await
            .expect("blocked worker must stop")
        });
        let released = bytes() == before && cassie.metrics()["runtime"]["running_queries"] == 0;
        assert!(cassie.execute_sql(&session, "SELECT 1", vec![]).is_ok());
        (
            tag,
            matches!(result, Err(ExportError::Disconnected)),
            held,
            released,
        )
    }

    /// Refs #2086.
    #[test]
    fn should_release_a_copy_worker_when_a_blocked_client_cancels() {
        // Arrange
        let action = Interruption::Cancel;

        // Act
        let result = blocked_export(action);

        // Assert
        assert_eq!(result, (b'H', true, true, true));
    }

    /// Refs #2086.
    #[test]
    fn should_release_a_copy_worker_when_a_blocked_client_disconnects() {
        // Arrange
        let action = Interruption::Disconnect;

        // Act
        let result = blocked_export(action);

        // Assert
        assert_eq!(result, (b'H', true, true, true));
    }

    /// Refs #2086.
    #[test]
    fn should_release_a_copy_worker_when_a_blocked_export_reaches_its_deadline() {
        // Arrange
        let action = Interruption::Deadline;

        // Act
        let result = blocked_export(action);

        // Assert
        assert_eq!(result, (b'H', true, true, true));
    }
}
