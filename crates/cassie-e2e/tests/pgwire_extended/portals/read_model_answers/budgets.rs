use std::num::NonZeroUsize;
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeLimits;
use cassie::types::Value;
use cassie_runtime::cache::ExecutionMode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, QueryResult};

use super::{
    block_on, first_binary_page, fixture_with_budget, wire, Connection, BOUNDED_JOIN,
    INVOICE_TEAM_INDEX, JOIN_ROWS, SHARED_BUDGET,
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

fn check_result(sql: &str, result: QueryResult) {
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
            check_result(sql, result);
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

/// Refs #1867
#[test]
fn should_admit_invoice_reads_at_their_measured_local_and_shared_peaks() {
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
        let first = first_binary_page(&mut reader).await;
        assert_eq!(
            first.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
            b"2TDDsZ"
        );
        let retained = runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes;
        assert!(retained > 0, "the wire portal still owns retained memory");

        for sql in [BOUNDED_JOIN, ORDERED] {
            // Warm planning, then measure the execution peak of an independent request.
            check_result(
                sql,
                cassie
                    .execute_sql(&session, sql, vec![])
                    .expect("warm query"),
            );
            let ample = runtime.query_controls(Instant::now());
            read_with_controls(&cassie, &session, sql, &ample, false);
            let peak = ample.peak_query_memory_bytes();
            let room = SHARED_BUDGET - usize::try_from(retained).expect("retained bytes fit");
            assert!(peak > 1 && peak < room, "{sql}: {peak}");

            // Act and assert: vary the request cap, then leave the same space in the pool.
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
        let completed = reader.statement("COMMIT").await;
        assert_eq!(
            completed.last().map(|(_, bytes)| bytes.as_slice()),
            Some(&b"I"[..])
        );
        assert_eq!(
            runtime
                .snapshot()
                .query
                .shared_current_accounted_memory_bytes,
            0
        );
        server.stop().await;
    });
}
