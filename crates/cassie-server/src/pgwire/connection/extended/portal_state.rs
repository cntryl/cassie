use tokio::io::AsyncWrite;

use super::super::response_write::write_terminal;
use super::super::result_frames::PortalFrameOwner;
use super::super::result_frames::QueryResultFrames;
use super::super::writers::ensure_row_widths;
use super::{
    write_frame, ExtendedQueryError, Portal, PortalSuspended, PreparedStatement, SessionState,
    Value,
};
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

#[cfg(test)]
#[path = "portal_state/materialized_frames_tests.rs"]
mod materialized_frames_tests;
#[path = "portal_state/materialized_rows.rs"]
mod materialized_rows;
#[cfg(test)]
#[path = "portal_state/ownership_tests.rs"]
mod ownership_tests;

use materialized_rows::MaterializedRows;

#[derive(Debug, Clone)]
pub(super) struct PortalExecution {
    pub(super) name: String,
    pub(super) statement_name: String,
    pub(super) prepared_id: u64,
    pub(super) params: Vec<Value>,
    pub(super) result_formats: Vec<i16>,
    pub(super) described: bool,
    pub(super) completed_command: Option<String>,
}

impl From<&Portal> for PortalExecution {
    fn from(portal: &Portal) -> Self {
        Self {
            name: portal.name.clone(),
            statement_name: portal.statement_name.clone(),
            prepared_id: portal.prepared_id,
            params: portal.params.clone(),
            result_formats: portal.result_formats.clone(),
            described: portal.described,
            completed_command: portal.completed_command.clone(),
        }
    }
}

pub(super) fn take_portal_execution(
    state: &mut SessionState,
    portal_name: &str,
) -> Option<(PortalExecution, Option<PortalSuspended>)> {
    let portal = state.portals.get_mut(portal_name)?;
    let suspended = portal.suspended.take();
    Some((PortalExecution::from(&*portal), suspended))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PortalFetchWindow {
    page_rows: usize,
    max_rows: usize,
    reaches_result_cap: bool,
    result_cap: usize,
}

impl PortalFetchWindow {
    pub(super) fn new(result_cap: usize, rows_emitted: usize, max_rows: usize) -> Self {
        let remaining = result_cap.saturating_sub(rows_emitted);
        let page_rows = if max_rows == 0 {
            remaining
        } else {
            max_rows.min(remaining)
        };
        Self {
            page_rows,
            max_rows,
            reaches_result_cap: page_rows == remaining,
            result_cap,
        }
    }

    pub(super) const fn page_rows(self) -> usize {
        self.page_rows
    }

    /// PostgreSQL suspends a portal whenever an `Execute` with a positive row
    /// limit returns exactly that many rows, even when none remain; the next
    /// `Execute` then reports completion.
    pub(super) const fn suspends(self, page_len: usize, rows_available: usize) -> bool {
        page_len < rows_available || (self.max_rows > 0 && page_len == self.max_rows)
    }

    pub(super) const fn rejects_lookahead(self, has_more: bool) -> bool {
        self.reaches_result_cap && has_more
    }

    fn overflow_error(self) -> ExtendedQueryError {
        ExtendedQueryError::cassie(&CassieError::ResourceLimit(format!(
            "query result row limit exceeded: more than {} rows",
            self.result_cap
        )))
    }
}

pub(super) struct FreshPortalWriteRequest<'a> {
    pub(super) state: &'a mut SessionState,
    pub(super) portal_name: &'a str,
    pub(super) portal: &'a PortalExecution,
    pub(super) prepared: &'a PreparedStatement,
    pub(super) result: QueryResult,
    pub(super) cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    pub(super) max_rows: usize,
    pub(super) result_cap: usize,
}

pub(super) async fn write_fresh_result(
    write_half: &mut (impl AsyncWrite + Unpin),
    request: FreshPortalWriteRequest<'_>,
) -> Result<(), ExtendedQueryError> {
    let FreshPortalWriteRequest {
        state,
        portal_name,
        portal,
        prepared,
        result,
        cancellation,
        max_rows,
        result_cap,
    } = request;
    let row_description_sent = portal.described || prepared.described;
    write_materialized_result(
        write_half,
        MaterializedPortalWriteRequest {
            state,
            portal_name,
            portal,
            result,
            cancellation,
            max_rows,
            result_cap,
            rows_emitted: 0,
            row_description_sent,
        },
    )
    .await
}

pub(super) struct MaterializedPortalWriteRequest<'a> {
    pub(super) state: &'a mut SessionState,
    pub(super) portal_name: &'a str,
    pub(super) portal: &'a PortalExecution,
    pub(super) result: QueryResult,
    pub(super) cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    pub(super) max_rows: usize,
    pub(super) result_cap: usize,
    pub(super) rows_emitted: usize,
    pub(super) row_description_sent: bool,
}

/// Serves a portal page from a fully materialized result, caching the
/// remainder for subsequent resumes instead of re-executing the query. This
/// is what keeps pagination stable across concurrent writes: once the rows
/// are fetched here, later `Execute` calls only slice the cached vector.
pub(super) async fn write_materialized_result(
    write_half: &mut (impl AsyncWrite + Unpin),
    request: MaterializedPortalWriteRequest<'_>,
) -> Result<(), ExtendedQueryError> {
    let MaterializedPortalWriteRequest {
        state,
        portal_name,
        portal,
        result,
        cancellation,
        max_rows,
        result_cap,
        rows_emitted,
        row_description_sent,
    } = request;
    let window = PortalFetchWindow::new(result_cap, rows_emitted, max_rows);
    if window.rejects_lookahead(result.row_count() > window.page_rows()) {
        clear_cancellation(state, cancellation.as_ref());
        return Err(window.overflow_error());
    }

    let page_len = window.page_rows().min(result.row_count());
    // PostgreSQL also sends PortalSuspended when a page exactly fills the row
    // limit, but nothing is retained unless rows actually remain: the next
    // Execute completes from `completed_command` without owning the result.
    let suspend_frame = window.suspends(page_len, result.row_count());
    let remains_suspended = page_len < result.row_count();
    // A retained page admits the complete physical payload in the connection's
    // portal budget. Advancing an offset does not release still-owned capacity.
    let result = if remains_suspended {
        result
            .try_clone_for_query(&state.portal_memory_controls)
            .inspect_err(|_| clear_cancellation(state, cancellation.as_ref()))
            .map_err(|error| ExtendedQueryError::cassie(&error))?
    } else {
        result
    };
    let (frames, cached_rows) = preflight_materialized_frames(
        &result,
        &portal.result_formats,
        cancellation.as_ref(),
        !suspend_frame,
    )
    .inspect_err(|_| clear_cancellation(state, cancellation.as_ref()))?;
    let storage = frames.into_storage();
    let (storage, mut frame_owner) = if remains_suspended {
        let mut owner = state
            .portal_frames
            .prepare(portal_name, storage, &state.portal_memory_controls)
            .inspect_err(|_| clear_cancellation(state, cancellation.as_ref()))
            .map_err(|error| ExtendedQueryError::cassie(&error))?;
        (owner.take_frames(), Some(owner))
    } else {
        (storage, None)
    };
    let mut frames = QueryResultFrames::from_storage(&result, page_len, storage);
    let row_description_sent = write_prepared_portal_page_frames(
        write_half,
        PortalPageFrames {
            result: &result,
            row_offset: 0,
            rows: &result.rows()[..page_len],
            result_formats: &portal.result_formats,
            row_description_already_sent: row_description_sent,
            remains_suspended: suspend_frame,
        },
        &mut frames,
        cached_rows.as_ref(),
        cancellation.as_ref(),
    )
    .await
    .inspect_err(|_| {
        clear_cancellation(state, cancellation.as_ref());
        state.portal_frames.release_empty();
    })?;
    drop(cached_rows);
    let storage = frames.into_storage();
    if let Some(owner) = &mut frame_owner {
        owner.restore_frames(storage);
    } else {
        drop(storage);
    }

    let completion = result.clone();
    let suspended = remains_suspended.then_some(PortalSuspended {
        result,
        row_offset: page_len,
        row_description_sent,
        streaming: false,
        rows_emitted: rows_emitted.saturating_add(page_len),
        cancellation,
        portal_memory: None,
    });
    store_portal_state(
        state,
        portal_name,
        row_description_sent,
        &completion,
        suspended,
        suspend_frame,
    );
    if let Some(owner) = frame_owner {
        if state
            .portals
            .get(portal_name)
            .is_some_and(|portal| portal.suspended.is_some())
        {
            state.portal_frames.publish(owner);
        }
    }
    state.portal_frames.release_empty();
    Ok(())
}

pub(super) struct SuspendedPortalWriteRequest<'a> {
    pub(super) state: &'a mut SessionState,
    pub(super) portal_name: &'a str,
    pub(super) portal: &'a PortalExecution,
    pub(super) suspended: PortalSuspended,
    pub(super) active_cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    pub(super) max_rows: usize,
    pub(super) result_cap: usize,
}

pub(super) async fn write_suspended_result(
    write_half: &mut (impl AsyncWrite + Unpin),
    request: SuspendedPortalWriteRequest<'_>,
) -> Result<(), ExtendedQueryError> {
    let SuspendedPortalWriteRequest {
        state,
        portal_name,
        portal,
        mut suspended,
        active_cancellation,
        max_rows,
        result_cap,
    } = request;
    let cancellation = active_cancellation.or_else(|| suspended.cancellation.clone());
    let mut frame_owner = state.portal_frames.take(portal_name);
    let output = async {
        let window = PortalFetchWindow::new(result_cap, suspended.rows_emitted, max_rows);
        if frame_owner.is_none() {
            suspended.result = suspended
                .result
                .try_clone_for_query(&state.portal_memory_controls)
                .map_err(|error| ExtendedQueryError::cassie(&error))?;
        }
        let rows = suspended
            .result
            .rows()
            .get(suspended.row_offset..)
            .ok_or_else(|| ExtendedQueryError::protocol("invalid suspended portal row offset"))?;
        if window.rejects_lookahead(rows.len() > window.page_rows()) {
            return Err(window.overflow_error());
        }
        let page_len = window.page_rows().min(rows.len());
        let suspend_frame = window.suspends(page_len, rows.len());
        let remains_suspended = page_len < rows.len();
        let mut frames = if let Some(owner) = &mut frame_owner {
            QueryResultFrames::from_storage(&suspended.result, page_len, owner.take_frames())
        } else {
            let (frames, _) = preflight_materialized_frames(
                &suspended.result,
                &portal.result_formats,
                cancellation.as_ref(),
                false,
            )?;
            let mut owner = state
                .portal_frames
                .prepare(
                    portal_name,
                    frames.into_storage(),
                    &state.portal_memory_controls,
                )
                .map_err(|error| ExtendedQueryError::cassie(&error))?;
            let storage = owner.take_frames();
            frame_owner = Some(owner);
            QueryResultFrames::from_storage(&suspended.result, page_len, storage)
        };
        let row_description_sent = write_prepared_portal_page_frames(
            write_half,
            PortalPageFrames {
                result: &suspended.result,
                row_offset: suspended.row_offset,
                rows: &rows[..page_len],
                result_formats: &portal.result_formats,
                row_description_already_sent: suspended.row_description_sent,
                remains_suspended: suspend_frame,
            },
            &mut frames,
            None,
            cancellation.as_ref(),
        )
        .await?;
        frame_owner
            .as_mut()
            .expect("prepared owner")
            .restore_frames(frames.into_storage());
        finish_suspended_page(
            state,
            portal_name,
            SuspendedPage {
                suspended,
                page_len,
                row_description_sent,
                remains_suspended,
                suspend_frame,
            },
            (&mut frame_owner, cancellation.as_ref()),
        );
        Ok(())
    }
    .await;
    if output.is_err() {
        clear_cancellation(state, cancellation.as_ref());
    }
    state.portal_frames.release_empty();
    output
}

struct SuspendedPage {
    suspended: PortalSuspended,
    page_len: usize,
    row_description_sent: bool,
    remains_suspended: bool,
    suspend_frame: bool,
}

fn finish_suspended_page(
    state: &mut SessionState,
    portal_name: &str,
    page: SuspendedPage,
    (frame_owner, cancellation): (
        &mut Option<PortalFrameOwner>,
        Option<&cassie_runtime::controls::QueryCancellationHandle>,
    ),
) {
    let SuspendedPage {
        mut suspended,
        page_len,
        row_description_sent,
        remains_suspended,
        suspend_frame,
    } = page;
    suspended.row_offset += page_len;
    suspended.row_description_sent = row_description_sent;
    suspended.rows_emitted = suspended.rows_emitted.saturating_add(page_len);
    let completion = suspended.result.clone();
    let retained = remains_suspended.then_some(suspended);
    store_portal_state(
        state,
        portal_name,
        row_description_sent,
        &completion,
        retained,
        suspend_frame,
    );
    publish_retained_portal_frames(state, portal_name, remains_suspended, frame_owner);
    if !remains_suspended {
        clear_cancellation(state, cancellation);
    }
}

fn publish_retained_portal_frames(
    state: &mut SessionState,
    portal_name: &str,
    remains_suspended: bool,
    frame_owner: &mut Option<PortalFrameOwner>,
) {
    if remains_suspended
        && state
            .portals
            .get(portal_name)
            .is_some_and(|portal| portal.suspended.is_some())
    {
        state
            .portal_frames
            .publish(frame_owner.take().expect("retained frame owner"));
    }
}

pub(super) struct StreamingPortalResult {
    pub(super) result: QueryResult,
    pub(super) cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    pub(super) has_more: bool,
    pub(super) rows_emitted: usize,
    pub(super) window: PortalFetchWindow,
    /// Whether a `RowDescription` already went out for this result, either
    /// through Describe(Portal) or a Describe(Statement) that landed after
    /// the portal was bound.
    pub(super) row_description_sent: bool,
}

pub(super) async fn write_streaming_result(
    write_half: &mut (impl AsyncWrite + Unpin),
    state: &mut SessionState,
    portal_name: &str,
    portal: &PortalExecution,
    streaming: StreamingPortalResult,
) -> Result<bool, ExtendedQueryError> {
    let StreamingPortalResult {
        result,
        cancellation,
        has_more,
        rows_emitted,
        window,
        row_description_sent,
    } = streaming;
    if window.rejects_lookahead(has_more) {
        clear_cancellation(state, cancellation.as_ref());
        return Err(window.overflow_error());
    }

    let page_len = result.row_count().min(window.page_rows());
    let suspend_frame = has_more || window.suspends(page_len, page_len);
    let result = if has_more {
        result
            .try_clone_for_query(&state.portal_memory_controls)
            .inspect_err(|_| clear_cancellation(state, cancellation.as_ref()))
            .map_err(|error| ExtendedQueryError::cassie(&error))?
    } else {
        result
    };
    let portal_memory = if has_more {
        Some(
            state
                .portal_memory_controls
                .reserve_query_memory(std::mem::size_of::<
                    crate::app::transport::portal::RetainedPortal,
                >())
                .inspect_err(|_| clear_cancellation(state, cancellation.as_ref()))
                .map_err(|error| ExtendedQueryError::cassie(&error))?,
        )
    } else {
        None
    };
    let row_description_sent = write_portal_page_frames(
        write_half,
        PortalPageFrames {
            result: &result,
            row_offset: 0,
            rows: &result.rows()[..page_len],
            result_formats: &portal.result_formats,
            row_description_already_sent: row_description_sent,
            remains_suspended: suspend_frame,
        },
        cancellation.as_ref(),
    )
    .await
    .inspect_err(|_| clear_cancellation(state, cancellation.as_ref()))?;

    let completion = result.clone();
    let suspended = has_more.then_some(PortalSuspended {
        row_offset: result.row_count(),
        result,
        row_description_sent,
        streaming: true,
        rows_emitted: rows_emitted.saturating_add(page_len),
        cancellation,
        portal_memory,
    });
    store_portal_state(
        state,
        portal_name,
        row_description_sent,
        &completion,
        suspended,
        suspend_frame,
    );
    Ok(has_more)
}

fn preflight_materialized_frames<'a>(
    result: &'a QueryResult,
    formats: &[i16],
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    reuse_rows: bool,
) -> Result<(QueryResultFrames<'a>, Option<MaterializedRows>), ExtendedQueryError> {
    ensure_row_widths(result.rows(), result.columns())
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    let mut frames = QueryResultFrames::try_new(result, result.rows(), formats)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    frames
        .description(result.columns(), formats)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    let mut cached_rows = if reuse_rows {
        MaterializedRows::try_new(result)
    } else {
        None
    };
    for (index, row) in result.rows().iter().enumerate() {
        check_cancellation(cancellation)?;
        frames
            .row(index, row, result.columns(), formats)
            .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
        if cached_rows
            .as_mut()
            .is_some_and(|cache| !cache.try_push(frames.bytes()))
        {
            // Keep checking the complete result before using the uncached path.
            cached_rows = None;
        }
    }
    frames
        .completion(true)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    frames
        .completion(false)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    Ok((frames, cached_rows))
}

struct PortalPageFrames<'a> {
    result: &'a QueryResult,
    /// Index of `rows[0]` within the result.
    row_offset: usize,
    rows: &'a [Vec<Value>],
    result_formats: &'a [i16],
    row_description_already_sent: bool,
    remains_suspended: bool,
}

async fn write_portal_page_frames(
    write_half: &mut (impl AsyncWrite + Unpin),
    page: PortalPageFrames<'_>,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<bool, ExtendedQueryError> {
    let PortalPageFrames {
        result,
        row_offset,
        rows,
        result_formats,
        row_description_already_sent,
        remains_suspended,
    } = page;
    let columns = result.columns();
    ensure_row_widths(rows, columns)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    let mut frames = QueryResultFrames::try_new(result, rows, result_formats)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    write_prepared_portal_page_frames(
        write_half,
        PortalPageFrames {
            result,
            row_offset,
            rows,
            result_formats,
            row_description_already_sent,
            remains_suspended,
        },
        &mut frames,
        None,
        cancellation,
    )
    .await
}

async fn write_prepared_portal_page_frames(
    write_half: &mut (impl AsyncWrite + Unpin),
    page: PortalPageFrames<'_>,
    frames: &mut QueryResultFrames<'_>,
    cached_rows: Option<&MaterializedRows>,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<bool, ExtendedQueryError> {
    let PortalPageFrames {
        result,
        row_offset,
        rows,
        result_formats,
        row_description_already_sent,
        remains_suspended,
    } = page;
    let columns = result.columns();
    // `Execute` never sends `RowDescription`; only Describe (or a simple
    // query) does, matching PostgreSQL.
    let row_description_sent = row_description_already_sent;
    if let Some(cached_rows) = cached_rows {
        for frame in cached_rows.frames() {
            check_cancellation(cancellation)?;
            write_frame(write_half, frame).await?;
        }
    } else {
        for (index, row) in rows.iter().enumerate() {
            check_cancellation(cancellation)?;
            frames
                .row(row_offset + index, row, columns, result_formats)
                .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
            write_frame(write_half, frames.bytes()).await?;
        }
    }
    check_cancellation(cancellation)?;
    frames
        .completion(remains_suspended)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    write_terminal(write_half, frames.bytes())
        .await
        .map_err(|error| ExtendedQueryError::write_failed(&error))?;
    Ok(row_description_sent)
}

fn check_cancellation(
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) -> Result<(), ExtendedQueryError> {
    if cancellation.is_some_and(cassie_runtime::controls::QueryCancellationHandle::is_canceled) {
        return Err(ExtendedQueryError::cassie(&CassieError::QueryCanceled));
    }
    Ok(())
}

/// Writes the reply for an `Execute` against a portal that already ran to
/// completion: PostgreSQL reports an empty `CommandComplete` and never runs
/// the statement again.
pub(super) async fn write_completed_portal(
    write_half: &mut (impl AsyncWrite + Unpin),
    command: &str,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), ExtendedQueryError> {
    let mut frames = QueryResultFrames::try_command(command, controls)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    frames
        .completion(false)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    write_terminal(write_half, frames.bytes())
        .await
        .map_err(|error| ExtendedQueryError::write_failed(&error))
}

/// `completed_command` marker for a completed portal that returned no rows and
/// therefore cannot be executed again.
pub(super) const NOT_RERUNNABLE: &str = "";

fn store_portal_state(
    state: &mut SessionState,
    portal_name: &str,
    row_description_sent: bool,
    completion: &QueryResult,
    suspended: Option<PortalSuspended>,
    suspend_frame: bool,
) {
    if let Some(portal) = state.portals.get_mut(portal_name) {
        // An exact row-limit fill can emit PortalSuspended without retaining rows.
        // Keep the trace until the next Execute sends CommandComplete.
        if suspend_frame {
            state.portal_owners.report_trace_suspension(portal_name);
        }
        portal.described |= row_description_sent;
        if suspended.is_none() {
            // Only row-returning portals report an empty completion when
            // re-executed; PostgreSQL refuses to re-run the others.
            portal.completed_command = Some(if completion.returns_rows() {
                exhausted_command_tag(completion.command())
            } else {
                NOT_RERUNNABLE.to_owned()
            });
        }
        portal.suspended = suspended;
    } else if let Some(cancellation) = suspended
        .as_ref()
        .and_then(|suspended| suspended.cancellation.as_ref())
    {
        state.clear_query_cancellation(cancellation);
    }
}

/// Rewrites a completed command tag to report zero affected rows, e.g.
/// `INSERT 0 1` becomes `INSERT 0 0` and `SELECT` becomes `SELECT 0`.
fn exhausted_command_tag(command: &str) -> String {
    match command.rsplit_once(' ') {
        Some((prefix, count)) if count.parse::<u64>().is_ok() => format!("{prefix} 0"),
        _ if command.eq_ignore_ascii_case("SELECT") => "SELECT 0".to_string(),
        _ => command.to_string(),
    }
}

fn clear_cancellation(
    state: &SessionState,
    cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
) {
    if let Some(cancellation) = cancellation {
        state.clear_query_cancellation(cancellation);
    }
}
