//! Spill output over the ordinary Execute and `DataRow` writers.

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;

use super::super::response_write::write_terminal;
use super::super::result_frames::QueryResultFrames;
use super::super::sorted_portal::{CancelWhileRunning, Owner};
use super::super::worker_lease::RetirementLease;
use super::portal_state::PortalExecution;
use super::{
    run_pgwire_blocking, write_frame, Cassie, CassieSession, ExtendedQueryError, SessionState,
};
use crate::app::transport::portal::sorted::{
    PreparedPortalOutput, SortSpillOffer, SortSpillStageCancellation,
};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

#[cfg(test)]
#[path = "sorted_portal/test_hooks.rs"]
pub(super) mod test_hooks;

const PAGE_ROWS: usize = 4;
const PAGE_OPERATION: &str = "pgwire_sorted_portal_page";

pub(super) enum Output {
    Fitted(QueryResult),
    Spilled(Owner),
}

pub(super) struct Stage {
    lease: RetirementLease,
    native: oneshot::Receiver<SortSpillStageCancellation>,
    #[cfg(all(test, feature = "scratch-held-write-test-hooks"))]
    probe_key: usize,
}

pub(super) fn offer(
    cassie: &Cassie,
    state: &SessionState,
    session: &CassieSession,
    portal: &PortalExecution,
    max_rows: usize,
    parsed: &crate::sql::ast::ParsedStatement,
) -> (Option<SortSpillOffer>, Option<Stage>) {
    if max_rows == 0
        || portal.name.is_empty()
        || !portal.params.is_empty()
        || !session.is_transaction_active()
        || session.is_implicit_transaction()
        || state.portal_reads.get(&portal.name).is_some()
        || !matches!(&parsed.statement, crate::sql::ast::QueryStatement::Select(select) if !select.order.is_empty())
        || cassie.runtime().limits().pgwire_sort_spill.is_none()
    {
        return (None, None);
    }
    let Some(lease) = RetirementLease::capture() else {
        return (None, None);
    };
    let Some(connection_slots) = state.sorted_portal.permits() else {
        return (None, None);
    };
    let (sender, native) = oneshot::channel();
    (
        Some(SortSpillOffer {
            connection_controls: state.portal_memory_controls.clone(),
            connection_slots,
            native_cancel: sender,
            binary_id: portal.result_formats.first() == Some(&1),
            frame_limit: super::super::writers::MAX_BACKEND_FRAME_BYTES,
        }),
        Some(Stage {
            lease,
            native,
            #[cfg(all(test, feature = "scratch-held-write-test-hooks"))]
            probe_key: test_hooks::key(cassie),
        }),
    )
}

pub(super) async fn run_prepared(
    cassie: &Arc<Cassie>,
    (offer, stage): (Option<SortSpillOffer>, Option<Stage>),
    cancellation: &QueryCancellationHandle,
    execute: impl FnOnce(
            Arc<Cassie>,
            Option<SortSpillOffer>,
        ) -> Result<(PreparedPortalOutput, QueryExecutionControls), CassieError>
        + Send
        + 'static,
) -> Result<(Output, QueryExecutionControls), CassieError> {
    let lease = stage.as_ref().map(|stage| stage.lease.clone());
    let work = run_pgwire_blocking(Arc::clone(cassie), "pgwire_extended_query", move |cassie| {
        let (result, controls) = execute(cassie, offer)?;
        let result = match result {
            PreparedPortalOutput::Fitted(result) => Output::Fitted(result),
            PreparedPortalOutput::Streamed(_) => {
                return Err(CassieError::Execution("unexpected COPY output".into()));
            }
            PreparedPortalOutput::Spilled(reader) => Output::Spilled(Owner::new(
                reader,
                lease.expect("offered listener retirement"),
            )),
        };
        Ok((result, controls))
    });
    if let Some(stage) = stage {
        stage.await_output(work, cancellation).await
    } else {
        work.await
    }
}

impl Stage {
    async fn await_output(
        mut self,
        work: impl Future<Output = Result<(Output, QueryExecutionControls), CassieError>>,
        cancellation: &QueryCancellationHandle,
    ) -> Result<(Output, QueryExecutionControls), CassieError> {
        tokio::pin!(work);
        #[cfg(all(test, feature = "scratch-held-write-test-hooks"))]
        if test_hooks::take_handoff(self.probe_key) {
            std::future::poll_fn(|context| {
                let _ = work.as_mut().poll(context);
                std::task::Poll::Ready(())
            })
            .await;
            std::future::pending::<()>().await;
        }
        let (result, native) = tokio::select! {
            biased;
            native = &mut self.native => {
                if let Ok(SortSpillStageCancellation { native, active, deadline }) = native {
                    let guard = CancelWhileRunning::new(native.clone(), self.lease.clone(), Some(active));
                    let result = guard.wait(work, cancellation, deadline).await;
                    (result, Some(native))
                } else {
                    (work.await, None)
                }
            }
            result = &mut work => (result, self.native.try_recv().ok().map(|stage| stage.native)),
        };
        let (mut result, controls) = result?;
        if let Output::Spilled(owner) = &mut result {
            owner.native = native;
        }
        Ok((result, controls))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // A successful send must still reach native cancellation if this
        // future is dropped before its first receive.
        self.native.close();
        if let Ok(native) = self.native.try_recv() {
            drop(self.lease.clone().retire(move || native.cancel()));
        }
    }
}

pub(super) struct Request<'a> {
    pub(super) state: &'a mut SessionState,
    pub(super) session: &'a CassieSession,
    pub(super) portal: &'a PortalExecution,
    pub(super) max_rows: usize,
}

pub(super) async fn resume(
    cassie: Arc<Cassie>,
    write_half: &mut (impl AsyncWrite + Unpin),
    request: Request<'_>,
    owner: Owner,
) -> Result<(), ExtendedQueryError> {
    let registration = request
        .state
        .backend_registration
        .as_ref()
        .ok_or_else(|| ExtendedQueryError::protocol("backend is not registered"))?;
    let guard = owner.cancellation.clone().map_or_else(
        || registration.begin_query(),
        |handle| registration.resume_query(handle),
    );
    let started = Instant::now();
    let mut controls = cassie
        .runtime()
        .query_controls_with_cancellation(started, guard.handle());
    request
        .session
        .apply_statement_timeout(&mut controls, started);
    write_execute(
        cassie,
        write_half,
        request,
        owner,
        &guard.handle(),
        &controls,
    )
    .await
}

pub(super) async fn write_execute(
    cassie: Arc<Cassie>,
    write_half: &mut (impl AsyncWrite + Unpin),
    request: Request<'_>,
    owner: Owner,
    cancellation: &QueryCancellationHandle,
    controls: &QueryExecutionControls,
) -> Result<(), ExtendedQueryError> {
    let mut owner = owner;
    if let Err(error) =
        owner.prepare_retention(&request.portal.name, &request.state.portal_memory_controls)
    {
        owner
            .retire()
            .await
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
        return Err(ExtendedQueryError::cassie(&error));
    }
    #[cfg(test)]
    let _pressure = test_hooks::resume_pressure(&cassie, controls);
    let _exposure = match owner.expose_execute_memory(controls) {
        Ok(exposure) => exposure,
        Err(error) => {
            owner
                .retire()
                .await
                .map_err(|error| ExtendedQueryError::cassie(&error))?;
            return Err(ExtendedQueryError::cassie(&error));
        }
    };
    let mut owner = Some(owner);
    let result = send_pages(
        &cassie,
        write_half,
        &request,
        &mut owner,
        (cancellation, controls),
    )
    .await;
    let result = match result {
        Ok(sent) => {
            request
                .session
                .statement_completed(u64::try_from(sent).unwrap_or(u64::MAX));
            let suspended = request.max_rows > 0 && sent == request.max_rows;
            send_terminal(write_half, sent, suspended, controls)
                .await
                .map(|()| suspended)
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(suspended) => {
            if suspended {
                request
                    .state
                    .portal_owners
                    .report_trace_suspension(&request.portal.name);
            }
            if let Some(mut owner) = owner {
                owner.suspend();
                owner.cancellation = Some(cancellation.clone());
                request.state.sorted_portal.retain(owner);
            } else if let Some(portal) = request.state.portals.get_mut(&request.portal.name) {
                portal.completed_command = Some("SELECT 0".into());
            }
            Ok(())
        }
        Err(error) => {
            if let Some(owner) = owner {
                owner
                    .retire()
                    .await
                    .map_err(|error| ExtendedQueryError::cassie(&error))?;
            }
            request.state.clear_portal_execution(&request.portal.name);
            Err(error)
        }
    }
}

async fn send_pages(
    cassie: &Arc<Cassie>,
    write_half: &mut (impl AsyncWrite + Unpin),
    request: &Request<'_>,
    owner: &mut Option<Owner>,
    (cancellation, controls): (&QueryCancellationHandle, &QueryExecutionControls),
) -> Result<usize, ExtendedQueryError> {
    let mut sent = 0;
    while let Some(reader) = owner.take() {
        let remaining = (request.max_rows > 0).then(|| request.max_rows - sent);
        let rows = remaining.map_or(PAGE_ROWS, |rows| rows.min(PAGE_ROWS));
        let exact_fill_suspends = remaining == Some(rows);
        let cancel = reader.cancel_guard();
        let session = request.session.clone();
        let active = controls.clone();
        let query = cancellation.clone();
        let page = run_pgwire_blocking(Arc::clone(cassie), PAGE_OPERATION, move |cassie| {
            let mut reader = reader;
            let result =
                reader
                    .reader()
                    .read_admitted_page(&cassie, &session, (&query, &active), rows);
            match result {
                Ok(page)
                    if reader.reader().remaining() > 0
                        || (exact_fill_suspends && page.row_count() == rows) =>
                {
                    Ok((Some(reader), page))
                }
                Ok(page) => {
                    reader.retire_on_worker();
                    Ok((None, page))
                }
                Err(error) => {
                    reader.retire_on_worker();
                    Err(error)
                }
            }
        });
        let page = if let Some(cancel) = cancel {
            cancel.wait(page, cancellation, controls.deadline).await
        } else {
            page.await
        };
        let (next, page) = page.map_err(|error| ExtendedQueryError::cassie(&error))?;
        *owner = next;
        #[cfg(test)]
        if test_hooks::fail_row_write(cassie) {
            let (mut broken, peer) = tokio::io::duplex(1);
            drop(peer);
            send_rows(&mut broken, &page, &request.portal.result_formats, controls).await?;
        }
        send_rows(write_half, &page, &request.portal.result_formats, controls).await?;
        sent += page.row_count();
        if remaining.is_some_and(|remaining| remaining == page.row_count()) {
            break;
        }
    }
    Ok(sent)
}

async fn send_rows(
    write_half: &mut (impl AsyncWrite + Unpin),
    page: &QueryResult,
    formats: &[i16],
    controls: &QueryExecutionControls,
) -> Result<(), ExtendedQueryError> {
    let mut frames = QueryResultFrames::try_new(page, page.rows(), formats)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    for (index, row) in page.rows().iter().enumerate() {
        controls
            .check_interruption()
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
        frames
            .row(index, row, page.columns(), formats)
            .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
        write_frame(write_half, frames.bytes()).await?;
    }
    Ok(())
}

async fn send_terminal(
    write_half: &mut (impl AsyncWrite + Unpin),
    row_count: usize,
    suspended: bool,
    controls: &QueryExecutionControls,
) -> Result<(), ExtendedQueryError> {
    controls
        .check_interruption()
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    let command = format!("SELECT {row_count}");
    let mut frames = QueryResultFrames::try_command(&command, controls)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    frames
        .completion(suspended)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    write_terminal(write_half, frames.bytes())
        .await
        .map_err(|error| ExtendedQueryError::write_failed(&error))
}
