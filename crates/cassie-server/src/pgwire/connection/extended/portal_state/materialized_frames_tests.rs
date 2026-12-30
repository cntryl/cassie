use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use tokio::io::AsyncWrite;

use super::{
    preflight_materialized_frames, write_materialized_result, ExtendedQueryError,
    MaterializedPortalWriteRequest, Portal, PortalExecution, QueryResultFrames, SessionState,
};
use crate::config::CassieRuntimeLimits;
use crate::types::{DataType, Value};
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::{ColumnMeta, QueryResult};

const FORMATS: &[i16] = &[0, 1];

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
}

fn output_rows(controls: &QueryExecutionControls, second: (&str, Value)) -> QueryResult {
    let mut builder = QueryResult::try_builder(controls).expect("result owner");
    builder
        .try_push_column(&ColumnMeta::text("payload"))
        .expect("text column");
    builder
        .try_push_column(&ColumnMeta::from_data_type("ordinal", &DataType::SmallInt))
        .expect("binary int2 column");
    for (text, ordinal) in [("first", Value::Int64(7)), second] {
        builder
            .try_push_row(&[Value::String(text.to_owned()), ordinal])
            .expect("result row");
    }
    builder.try_set_command("SELECT").expect("command");
    builder.finish().expect("result")
}

fn ordinary_output(result: &QueryResult) -> (Vec<u8>, usize) {
    let mut frames = QueryResultFrames::try_new(result, result.rows(), FORMATS)
        .expect("ordinary output scratch");
    let mut bytes = Vec::new();
    for (index, row) in result.rows().iter().enumerate() {
        frames
            .row(index, row, result.columns(), FORMATS)
            .expect("ordinary DataRow");
        bytes.extend_from_slice(frames.bytes());
    }
    frames.completion(false).expect("ordinary CommandComplete");
    bytes.extend_from_slice(frames.bytes());
    (bytes, result.admission().tracker_used_bytes())
}

async fn execute_materialized(
    writer: &mut (impl AsyncWrite + Unpin),
    limits: &CassieRuntimeLimits,
    result: QueryResult,
    cancellation: Option<QueryCancellationHandle>,
) -> Result<(), ExtendedQueryError> {
    let mut state = SessionState::new(limits);
    let portal = Portal {
        name: "output".to_owned(),
        statement_name: "source".to_owned(),
        prepared_id: 1,
        params: Vec::new(),
        parameter_memory: Vec::new(),
        result_formats: FORMATS.to_vec(),
        described: false,
        suspended: None,
        completed_command: None,
    };
    let execution = PortalExecution::from(&portal);
    state.portals.insert(portal.name.clone(), portal);
    let outcome = write_materialized_result(
        writer,
        MaterializedPortalWriteRequest {
            state: &mut state,
            portal_name: "output",
            portal: &execution,
            result,
            cancellation,
            max_rows: 0,
            result_cap: limits.max_result_rows,
            rows_emitted: 0,
            row_description_sent: false,
        },
    )
    .await;
    let portal = &state.portals["output"];
    assert!(portal.suspended.is_none());
    assert!(
        !portal.described,
        "Execute does not mark a portal described"
    );
    if outcome.is_ok() {
        assert_eq!(portal.completed_command.as_deref(), Some("SELECT 0"));
    } else {
        assert!(portal.completed_command.is_none());
    }
    outcome
}

/// Refs #1864.
#[test]
fn should_reuse_preflighted_materialized_rows_with_identical_wire_order() {
    // Arrange
    let limits = CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let result = output_rows(&controls, ("second", Value::Null));
    let (ordinary, baseline_bytes) = ordinary_output(&result);
    let mut output = Vec::new();

    // Act
    let cache_bytes = {
        let (_scratch, rows) = preflight_materialized_frames(&result, FORMATS, None, true)
            .expect("complete preflight");
        assert!(
            rows.is_some(),
            "the small completed page should retain its encoded rows"
        );
        controls.current_query_memory_bytes()
    };
    runtime()
        .block_on(execute_materialized(&mut output, &limits, result, None))
        .expect("write completed materialized page");

    // Assert
    assert!(
        cache_bytes > baseline_bytes,
        "retained frames are query-accounted"
    );
    assert_eq!(output, ordinary);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864.
#[test]
fn should_write_materialized_rows_when_cache_admission_or_size_refuses_reuse() {
    // Arrange
    let limits = CassieRuntimeLimits::default();
    let max_cached = super::materialized_rows::MAX_CACHED_BYTES;
    let near_limit = "x".repeat(max_cached - 64);
    for (text, constrain_budget) in [("second", true), (near_limit.as_str(), false)] {
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let result = output_rows(&controls, (text, Value::Int64(9)));
        let (ordinary, mandatory_bytes) = ordinary_output(&result);
        let competing = constrain_budget.then(|| {
            controls
                .reserve_query_memory(limits.query_memory_budget_bytes - mandatory_bytes)
                .expect("leave just enough admission for mandatory output scratch")
        });
        let mut output = Vec::new();

        // Act
        {
            let (_scratch, cache) = preflight_materialized_frames(&result, FORMATS, None, true)
                .expect("ordinary preflight under fallback");
            assert!(cache.is_none(), "optional row cache must fall back");
        }
        runtime()
            .block_on(execute_materialized(&mut output, &limits, result, None))
            .expect("write fallback page");
        drop(competing);

        // Assert
        assert!(
            ordinary.len() < max_cached,
            "raw frame length fits the cache limit"
        );
        assert_eq!(output, ordinary);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

/// Refs #1864.
#[test]
fn should_preflight_a_late_materialized_encoding_error_before_writing_any_row() {
    // Arrange
    let limits = CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let result = output_rows(&controls, ("second", Value::Int64(i64::from(i16::MAX) + 1)));
    let mut output = Vec::new();

    // Act
    let error = runtime()
        .block_on(execute_materialized(&mut output, &limits, result, None))
        .expect_err("second binary int2 value must fail encoding");

    // Assert
    assert_eq!(error.pg_error.message, "int2 out of range");
    assert_eq!(output.as_slice(), &[] as &[u8]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

struct CancelAfterRow {
    cancellation: QueryCancellationHandle,
    tags: Vec<u8>,
}

impl AsyncWrite for CancelAfterRow {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.tags.push(bytes[0]);
        self.cancellation.cancel();
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Refs #1864.
#[test]
fn should_honor_cancellation_before_writing_materialized_rows() {
    // Arrange
    let limits = CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let result = output_rows(&controls, ("second", Value::Null));
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let mut output = Vec::new();

    // Act
    let error = runtime()
        .block_on(execute_materialized(
            &mut output,
            &limits,
            result,
            Some(cancellation),
        ))
        .expect_err("a canceled materialized page must emit no rows");

    // Assert
    assert_eq!(error.pg_error.code, "57014");
    assert_eq!(output.as_slice(), &[] as &[u8]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864.
#[test]
fn should_honor_cancellation_between_cached_rows() {
    // Arrange
    let limits = CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
    let result = output_rows(&controls, ("second", Value::Null));
    let cancellation = QueryCancellationHandle::new();
    let mut writer = CancelAfterRow {
        cancellation: cancellation.clone(),
        tags: Vec::new(),
    };

    // Act
    let error = runtime()
        .block_on(execute_materialized(
            &mut writer,
            &limits,
            result,
            Some(cancellation),
        ))
        .expect_err("canceling after the first DataRow must interrupt output");

    // Assert
    assert_eq!(error.pg_error.code, "57014");
    assert_eq!(writer.tags, b"D");
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
