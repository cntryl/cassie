use super::*;
use crate::app::CassieError;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::executor::execution::entrypoints::{enter_statement_read, statement_read_controls};
use crate::runtime::QueryCancellationHandle;
use crate::sql::ast::WindowFrameBound;
use std::time::Instant;

fn fixture() -> (Cassie, CassieSession, String) {
    let config = CassieRuntimeConfig {
        password: "compact-frame-fixture".to_owned(),
        ..CassieRuntimeConfig::default()
    };
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory-backed window fixture");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE frame_source (category TEXT, score INT, sort_id TEXT)",
            vec![],
        )
        .expect("create frame table");
    let collection = cassie.midge.canonical_collection_name("frame_source");
    put(&cassie, &collection, "before", 1);
    (cassie, session, collection)
}

fn put(cassie: &Cassie, collection: &str, id: &str, score: i32) {
    cassie
        .midge
        .put_document(
            collection,
            Some(id.to_owned()),
            serde_json::json!({"category": "a", "score": score, "sort_id": id}),
        )
        .expect("write frame row");
}

fn selection<'a>(collection: &'a str, bounds: &'a WindowFrame) -> Selection<'a> {
    Selection {
        collection,
        partition: "category",
        score: "score",
        final_key: "sort_id",
        frames: [
            Frame {
                bounds,
                first: true,
            },
            Frame {
                bounds,
                first: false,
            },
        ],
    }
}

fn current_row() -> WindowFrame {
    WindowFrame {
        unit: WindowFrameUnit::Rows,
        start: WindowFrameBound::CurrentRow,
        end: WindowFrameBound::CurrentRow,
        exclusion: WindowFrameExclusion::NoOthers,
    }
}

#[test]
fn should_use_one_statement_snapshot_for_both_projected_window_passes() {
    // Arrange
    let (cassie, session, collection) = fixture();
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let statement = statement_read_controls(&cassie, Some(&session), &controls)
        .expect("capture statement read");
    let bounds = current_row();
    let source = ProjectedSource {
        cassie: &cassie,
        session: Some(&session),
        controls: &statement,
        selection: selection(&collection, &bounds),
    };
    let scope = enter_statement_read(&statement);

    // Act
    let first = source
        .open()
        .expect("open eligibility scan")
        .expect("row cursor");
    let count = source
        .visit(first, 0, |count, _| {
            *count += 1;
            Ok(true)
        })
        .expect("visit eligibility rows")
        .expect("eligible rows");
    {
        let _writer_scope = crate::midge::adapter::StatementReadScope::enter(None);
        put(&cassie, &collection, "after", 2);
    }
    let second = source
        .open()
        .expect("open execution scan")
        .expect("row cursor");
    let rows = source
        .visit(
            second,
            AdmittedWindowBuffer::new(count, &statement).expect("rows"),
            |rows, document| {
                Row::push(rows, document, &source.selection)?;
                Ok(true)
            },
        )
        .expect("visit execution rows")
        .expect("execution rows");

    // Assert
    assert_eq!(count, 1);
    assert_eq!(rows.values.len(), 1);
    assert_eq!(rows.values[0].score, Some(1));
    drop(rows);
    drop(scope);
    drop(statement);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_projected_window_rows_when_canceled_after_retaining_a_row() {
    // Arrange
    let (cassie, session, collection) = fixture();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let statement = statement_read_controls(&cassie, Some(&session), &controls)
        .expect("capture statement read");
    let bounds = current_row();
    let source = ProjectedSource {
        cassie: &cassie,
        session: Some(&session),
        controls: &statement,
        selection: selection(&collection, &bounds),
    };
    let _scope = enter_statement_read(&statement);
    let cursor = source
        .open()
        .expect("open execution scan")
        .expect("row cursor");
    let rows = AdmittedWindowBuffer::new(1, &statement).expect("rows");
    let initial = statement.current_query_memory_bytes() - rows.memory.bytes();

    // Act
    let outcome = source.visit(cursor, rows, |rows, document| {
        Row::push(rows, document, &source.selection)?;
        cancellation.cancel();
        Ok(true)
    });

    // Assert
    assert!(matches!(
        outcome,
        Err(QueryError::Cassie(CassieError::QueryCanceled))
    ));
    assert_eq!(statement.current_query_memory_bytes(), initial);
}

#[test]
fn should_refuse_the_projected_window_below_its_peak_and_release_owners() {
    // Arrange
    let (cassie, session, _) = fixture();
    let statement = crate::sql::parse_statement(
        "SELECT category, score,
            FIRST_VALUE(score) OVER (PARTITION BY category ORDER BY score
                ROWS BETWEEN CURRENT ROW AND CURRENT ROW) AS first_score,
            LAST_VALUE(score) OVER (PARTITION BY category ORDER BY score
                ROWS BETWEEN CURRENT ROW AND CURRENT ROW) AS last_score
         FROM frame_source ORDER BY category, score, sort_id",
    )
    .expect("parse the direct framed window");
    let plan =
        super::super::super::build_logical_plan_in_session(&cassie, Some(&session), &statement)
            .expect("plan the direct framed window");
    assert!(Selection::from_plan(&plan).is_some(), "compact window plan");
    let run = |controls: &QueryExecutionControls| {
        let statement = statement_read_controls(&cassie, Some(&session), controls)
            .expect("capture statement read");
        let _scope = enter_statement_read(&statement);
        try_run(&cassie, Some(&session), &plan, &HashMap::new(), &statement)
    };
    let ample =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let result = run(&ample)
        .expect("admit the query")
        .expect("compact window result");
    assert_eq!(result.rows().len(), 1);
    drop(result);
    let tight = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: ample.peak_query_memory_bytes() - 1,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );

    // Act
    let refused = run(&tight);

    // Assert
    let Err(QueryError::Cassie(error @ CassieError::ResourceLimit(_))) = refused else {
        panic!("expected a governed memory refusal, got {refused:?}");
    };
    assert_eq!(error.descriptor().sql_state, "54000");
    assert_eq!(ample.current_query_memory_bytes(), 0);
    assert_eq!(tight.current_query_memory_bytes(), 0);
}
