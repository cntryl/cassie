//! `COPY ... TO STDOUT`: runs the query and streams its rows as copy data.

use std::collections::HashMap;

use cassie_runtime::CassieError;

use super::super::blocking::prepare_pgwire_worker;
use super::super::writers::write_command_complete;
use super::super::{
    cassie_pg_error, run_pgwire_blocking, write_copy_data, write_copy_done,
    write_copy_out_response, write_ready_for_query, Arc, AsyncWrite, Cassie, CassieSession,
};
use super::request::CopyWireFormat;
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
    let result = match query_copy_source(&cassie, &session, source, cancellation).await {
        Ok(result) => result,
        Err(error) => {
            return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await
        }
    };

    let columns = result.columns();
    let header = output::encode_header(&request, columns);
    if write_copy_out_response(
        write_half,
        columns.len(),
        output::response_format(request.format),
    )
    .await
    .is_err()
    {
        return SimpleCopyOutcome::ConnectionClosed;
    }

    if request.format != CopyWireFormat::Binary {
        if let Some(header) = header {
            if write_copy_data(write_half, &header).await.is_err() {
                return SimpleCopyOutcome::ConnectionClosed;
            }
        }
    }
    let mut binary_prefix = (request.format == CopyWireFormat::Binary).then(output::binary_header);
    for row in result.rows() {
        let encoded = match output::encode_row(&request, columns, row) {
            Ok(encoded) => encoded,
            Err(error) => {
                return write_copy_error(write_half, &session, &cassie_pg_error(&error)).await
            }
        };
        let data = if let Some(mut prefix) = binary_prefix.take() {
            prefix.extend_from_slice(&encoded);
            prefix
        } else {
            encoded
        };
        if write_copy_data(write_half, &data).await.is_err() {
            return SimpleCopyOutcome::ConnectionClosed;
        }
    }
    if request.format == CopyWireFormat::Binary {
        // Without a row, the header and the trailer are one message.
        let mut end = binary_prefix.unwrap_or_default();
        end.extend_from_slice(&output::binary_trailer());
        if write_copy_data(write_half, &end).await.is_err() {
            return SimpleCopyOutcome::ConnectionClosed;
        }
    }
    session.statement_completed(result.affected_rows());
    let command = format!("COPY {}", result.row_count());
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

/// Runs the query of a `COPY ... TO`, on a worker that it waits for like any
/// other statement.
async fn query_copy_source(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    (query_sql, statement): CopySource,
    cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<cassie_runtime::QueryResult, CassieError> {
    let admission = match cancellation.as_ref() {
        Some(cancellation) => {
            prepare_pgwire_worker(cassie, session, &statement, cancellation).await?
        }
        None => None,
    };
    let session = session.clone();
    run_pgwire_blocking(Arc::clone(cassie), "pgwire_copy_to_stdout", move |cassie| {
        match cancellation.as_ref() {
            Some(cancellation) => {
                cassie.execute_admitted_copy_query(&session, &query_sql, (cancellation, admission))
            }
            None => cassie.execute_sql(&session, &query_sql, Vec::new()),
        }
    })
    .await
}
