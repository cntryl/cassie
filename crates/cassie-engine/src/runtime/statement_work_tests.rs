use crate::app::StatementReadControls;
use std::time::Instant;

use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::StatementWorkCounts;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

#[test]
fn should_count_work_recorded_by_a_worker_clone_for_the_statement() {
    // Arrange
    let statement = controls();
    let worker = statement.clone();

    // Act
    std::thread::spawn(move || {
        worker.statement_work().record_storage("data", false);
        worker.statement_work().record_search(5, 2);
    })
    .join()
    .expect("worker");

    // Assert
    assert_eq!(
        statement.statement_work().counts(),
        StatementWorkCounts {
            data_reads: 1,
            candidates: 5,
            results: 2,
            ..StatementWorkCounts::default()
        }
    );
}

#[test]
fn should_count_the_work_of_derived_controls_for_the_statement() {
    // Arrange
    let statement = controls();
    let captured = statement.with_statement_read(None);
    let observed = statement.observe_ordered_join();

    // Act
    captured.statement_work().record_storage("data", false);
    observed.statement_work().record_storage("temp", true);

    // Assert
    let counts = statement.statement_work().counts();
    assert_eq!((counts.data_reads, counts.temp_writes), (1, 1));
}

#[test]
fn should_keep_the_work_of_separate_statements_apart() {
    // Arrange
    let first = controls();
    let second = controls();

    // Act
    first.statement_work().record_storage("temp", true);

    // Assert
    assert_eq!(
        second.statement_work().counts(),
        StatementWorkCounts::default()
    );
}

#[test]
fn should_ignore_storage_work_that_feedback_does_not_describe() {
    // Arrange
    let statement = controls();
    let work = statement.statement_work();

    // Act
    for (family, write) in [
        ("data", false),
        ("DATA", true),
        ("temp", true),
        ("temp", false),
        ("schema", true),
    ] {
        work.record_storage(family, write);
    }

    // Assert
    assert_eq!(
        work.counts(),
        StatementWorkCounts {
            data_reads: 1,
            data_writes: 1,
            temp_writes: 1,
            ..StatementWorkCounts::default()
        }
    );
}

#[test]
fn should_report_only_the_work_done_after_an_earlier_reading() {
    // Arrange
    let statement = controls();
    let work = statement.statement_work();
    work.record_storage("data", false);
    let earlier = work.counts();

    // Act
    work.record_storage("data", false);
    work.record_storage("data", false);

    // Assert
    assert_eq!(work.counts().since(earlier).data_reads, 2);
}

#[test]
fn should_count_temp_writes_but_not_temp_reads() {
    // Arrange
    let statement = controls();
    let work = statement.statement_work();

    // Act
    work.record_storage("temp", true);
    work.record_storage("temp", false);

    // Assert
    let counts = work.counts();
    assert_eq!(counts.temp_writes, 1);
    assert_eq!(counts.data_reads, 0);
}
