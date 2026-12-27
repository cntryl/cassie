use std::num::NonZeroUsize;
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeLimits;
use cassie::runtime::{RuntimeMetricsSnapshot, RuntimeState};
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, QueryResult};

use super::{
    assert_complete, bind_first_binary_page, block_on, fixture_with_budget, prepare_binary_page,
    wire, Connection, BOUNDED_JOIN, INVOICE_TEAM_INDEX, JOIN_ROWS, SHARED_BUDGET,
};

const ORDERED: &str = "SELECT id, cents FROM invoice WHERE tenant = 7
                       ORDER BY booked DESC NULLS LAST, id DESC";
const ORDERED_ROWS: [(i64, Option<i64>); 8] = [
    (7, None),
    (9, Some(-1)),
    (8, Some(0)),
    (4, Some(10)),
    (2, Some(20)),
    (1, Some(20)),
    (3, Some(-5)),
    (5, Some(10)),
];

fn expected_rows(sql: &str) -> Vec<(i64, Option<i64>)> {
    if sql == BOUNDED_JOIN {
        JOIN_ROWS
            .map(|(invoice, team)| (invoice, Some(team)))
            .to_vec()
    } else {
        ORDERED_ROWS.to_vec()
    }
}

fn check_result(sql: &str, result: &QueryResult) {
    let mut rows: Vec<_> = result
        .rows()
        .iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(id), Value::Int64(value)] => (*id, Some(*value)),
            [Value::Int64(id), Value::Null] => (*id, None),
            _ => panic!("unexpected row: {row:?}"),
        })
        .collect();
    if sql == BOUNDED_JOIN {
        rows.sort_unstable();
    }
    assert_eq!(rows, expected_rows(sql));
}

fn read_with_controls(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    controls: &QueryExecutionControls,
    short: bool,
) {
    let before = cassie.runtime().snapshot();
    let result = cassie.execute_sql_with_controls(
        session,
        sql,
        vec![],
        ExecutionMode::SimpleQuery,
        controls,
    );
    let after = cassie.runtime().snapshot();
    let refusals = controls.request_memory().budget_refusal_revision();
    if short {
        assert!(
            refusals > 0,
            "the one-byte control must refuse an allocation: {sql}"
        );
    } else {
        assert_eq!(refusals, 0, "ample or exact allowance: {sql}");
    }
    match result {
        Ok(result) => {
            if sql == BOUNDED_JOIN {
                assert_eq!(after.joins.executions - before.joins.executions, 1);
                assert_eq!(
                    after.joins.output_rows_total - before.joins.output_rows_total,
                    8
                );
                assert_eq!(after.joins.last_strategy, "vectorized");
                assert!(after.read_paths.index_seek_scans > before.read_paths.index_seek_scans);
            } else {
                assert!(after.read_paths.collection_scans > before.read_paths.collection_scans);
            }
            check_result(sql, &result);
        }
        Err(CassieError::ResourceLimit(message)) if short => {
            assert!(
                message.starts_with("query memory budget exceeded:"),
                "{message}"
            );
        }
        Err(error) => panic!("{sql}: {error}"),
    }
    assert_eq!(controls.current_query_memory_bytes(), 0, "{sql}");
    assert_eq!(after.runtime.active_operator_workers, 0);
}

async fn assert_portal_retirement(
    reader: &mut Connection,
    runtime: &RuntimeState,
    baseline: &RuntimeMetricsSnapshot,
    prepared_only: &RuntimeMetricsSnapshot,
) {
    let completed = reader.statement("COMMIT").await;
    assert_complete(&completed, b"COMMIT\0", b"I");
    let committed = runtime.snapshot();
    assert_eq!(committed.pgwire.portals, baseline.pgwire.portals);
    assert_eq!(
        committed.pgwire.prepared_statements,
        prepared_only.pgwire.prepared_statements
    );
    assert_eq!(
        committed.query.shared_current_accounted_memory_bytes,
        prepared_only.query.shared_current_accounted_memory_bytes
    );
    reader
        .send(vec![
            wire::close_statement_frame("invoice_binary"),
            wire::sync_frame(),
        ])
        .await;
    let closed = reader.ready().await;
    assert_eq!(
        closed.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        b"3Z"
    );
    assert_eq!(
        closed.last().map(|(_, bytes)| bytes.as_slice()),
        Some(&b"I"[..])
    );
    let released = runtime.snapshot();
    assert_eq!(
        released.pgwire.prepared_statements,
        baseline.pgwire.prepared_statements
    );
    assert_eq!(released.query.shared_current_accounted_memory_bytes, 0);
}

/// Refs #1867
#[test]
fn should_admit_invoice_reads_at_the_measured_memory_boundary() {
    // Arrange
    block_on(async {
        let cassie = fixture_with_budget("", NonZeroUsize::new(SHARED_BUDGET));
        let runtime = cassie.runtime();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(&session, INVOICE_TEAM_INDEX, vec![])
            .expect("join index");
        let server = wire::spawn_server(cassie.clone()).await;
        let mut reader = Connection::open(&server).await;
        reader.statement("BEGIN").await;
        let baseline = runtime.snapshot();
        assert_eq!(baseline.query.shared_current_accounted_memory_bytes, 0);
        prepare_binary_page(&mut reader).await;
        let prepared_only = runtime.snapshot();
        assert_eq!(
            prepared_only.pgwire.prepared_statements,
            baseline.pgwire.prepared_statements + 1
        );
        let prepared_bytes = prepared_only.query.shared_current_accounted_memory_bytes;
        assert!(prepared_bytes > 0);
        let first = bind_first_binary_page(&mut reader).await;
        assert_eq!(
            first.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"2TDDsZ"
        );
        let retained = runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes;
        assert!(
            retained > prepared_bytes,
            "the wire portal still owns retained memory"
        );

        // Act
        for sql in [BOUNDED_JOIN, ORDERED] {
            // Warm planning, then measure the execution peak of an independent request.
            check_result(
                sql,
                &cassie
                    .execute_sql(&session, sql, vec![])
                    .expect("warm query"),
            );
            let ample = runtime.query_controls(Instant::now());
            read_with_controls(&cassie, &session, sql, &ample, false);
            let peak = ample.peak_query_memory_bytes();
            let room = SHARED_BUDGET - usize::try_from(retained).expect("retained bytes fit");
            assert!(peak > 1 && peak < room, "{sql}: {peak}");

            // Vary the request cap, then leave the same space in the pool.
            for local_budget in [peak - 1, peak] {
                let limits = CassieRuntimeLimits {
                    query_memory_budget_bytes: local_budget,
                    ..runtime.limits()
                };
                let local = QueryExecutionControls::from_limits(&limits, Instant::now());
                read_with_controls(&cassie, &session, sql, &local, local_budget < peak);

                let competing = runtime.query_controls(Instant::now());
                let held = competing
                    .reserve_query_memory(room - local_budget)
                    .expect("competing shared charge");
                let shared = runtime.query_controls(Instant::now());
                read_with_controls(&cassie, &session, sql, &shared, local_budget < peak);
                drop(held);
                assert_eq!(
                    runtime
                        .snapshot()
                        .query
                        .shared_current_accounted_memory_bytes,
                    retained
                );
            }
        }
        // Assert
        assert_portal_retirement(&mut reader, runtime, &baseline, &prepared_only).await;
        server.stop().await;
    });
}
