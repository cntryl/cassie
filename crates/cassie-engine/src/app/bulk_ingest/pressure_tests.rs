use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::midge::adapter::PublicationControlScope;
use crate::sql::ast::QueryStatement;
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::documents::copy_retry_test_hooks::{self, Boundary};
use cassie_storage::adapter::{set_document_write_storage_failures, DocumentWriteStorageFailure};

#[test]
fn should_preserve_the_embedded_copy_deadline_category_under_storage_pressure() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory store");
    cassie.startup().expect("start store");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, "CREATE TABLE pressure_rows (id INTEGER)", vec![])
        .expect("create fixture");
    let QueryStatement::Copy(copy) =
        crate::sql::parse_statement("COPY pressure_rows FROM STDIN WITH (FORMAT CSV)")
            .expect("embedded COPY statement")
            .statement
    else {
        panic!("expected COPY statement");
    };
    cassie
        .copy_from_csv_stdin(&session, &copy, b"1\n")
        .expect("committed prefix");
    let waited = Rc::new(Cell::new(false));
    let observed = Rc::clone(&waited);
    let hook = copy_retry_test_hooks::observe(move |boundary| match boundary {
        Boundary::Attempt if !observed.get() => {
            set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, 1);
        }
        Boundary::AfterWait { deadline, .. } => {
            observed.set(true);
            let deadline = deadline.expect("admitted embedded query deadline");
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        Boundary::Attempt => {}
    });
    let mut controls =
        QueryExecutionControls::from_limits(&cassie.runtime().limits(), Instant::now());
    controls.deadline = Some(Instant::now() + Duration::from_secs(2));

    // Act
    let scope = PublicationControlScope::enter(Some(&controls));
    let error = cassie
        .copy_from_csv_stdin(&session, &copy, b"2\n3\n")
        .expect_err("embedded COPY timed out under pressure");
    drop(scope);
    drop(hook);
    let visible = cassie
        .execute_sql(&session, "SELECT id FROM pressure_rows", vec![])
        .expect("read committed rows");

    // Assert
    assert!(waited.get());
    assert!(matches!(error, CassieError::DeadlineExceeded));
    assert_eq!(error.descriptor().http_status, 504);
    assert_eq!(visible.rows(), [[Value::Int64(1)]]);
}
