//! Statement spans, and which of them one transaction commit serves.

use crate::app::CassieSession;
use crate::sql::ast::{
    DomainAction, ExtensionAction, QueryStatement, SessionObjectStatement, TransactionAction,
    TypeAction,
};
use crate::trace_context::finish_span;
use crate::trace_context::slow_statement::{ScanSummary, SlowStatement};
use cassie_runtime::controls::QueryExecutionControls;
use opentelemetry::trace::{SpanContext, TraceContextExt as _};
use std::time::Duration;
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

/// Retire diagnostic ownership after the terminal frame attempt, including failed writes.
pub(super) async fn after_terminal_write<T>(
    write: impl std::future::Future<Output = T>,
    finish: impl FnOnce(),
) -> T {
    let result = write.await;
    finish();
    result
}

pub(super) fn observe_simple_statement(
    statement: &QueryStatement,
) -> (Span, Option<SlowStatement>) {
    let operation = operation_name(statement);
    let trace = simple_statement_span(operation);
    record_summary(&trace, statement);
    (trace, SlowStatement::start(operation))
}

pub(super) fn record_summary(trace: &Span, statement: &QueryStatement) {
    if !trace.is_disabled() && matches!(statement, QueryStatement::Select(_)) {
        trace.set_attribute(
            "db.query.summary",
            summary(statement, crate::trace_context::table_names_enabled()),
        );
    }
}

fn summary(statement: &QueryStatement, include_names: bool) -> String {
    let operation = operation_name(statement);
    if include_names {
        if let QueryStatement::Select(select) = statement {
            if let crate::sql::ast::QuerySource::Collection(path) = &select.source {
                if let [name] = path.components() {
                    if !name.is_delimited()
                        && name.value().len() <= 128
                        && name
                            .value()
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    {
                        return format!("{operation} {}", name.value());
                    }
                }
            }
        }
    }
    operation.to_owned()
}

/// The value of `db.system.name` on every statement span.
pub(super) const DB_SYSTEM_NAME: &str = "cassie";

/// Most spans one commit links to. It matches the exporter's link limit.
const MAX_LINKED_STATEMENTS: usize = 128;

/// The span of one Simple Query statement, named only by its operation keyword.
pub(super) fn simple_statement_span(operation: &'static str) -> Span {
    tracing::info_span!(
        target: "cassie::otel",
        "pgwire.simple_query",
        otel.kind = "server",
        otel.status_code = tracing::field::Empty,
        db.system.name = DB_SYSTEM_NAME,
        db.operation.name = operation,
        db.response.status_code = tracing::field::Empty,
    )
}

pub(super) fn observe_scan(
    trace: &Span,
    statement: &QueryStatement,
    admission: Option<&crate::runtime::PgwireQueryAdmission>,
    observe_slow: bool,
) {
    if !matches!(statement, QueryStatement::Select(_)) || (!observe_slow && trace.is_disabled()) {
        return;
    }
    if let Some(admission) =
        admission.filter(|_| observe_slow || trace.context().span().span_context().is_sampled())
    {
        admission.observe_source_reads();
        if observe_slow {
            admission.observe_phases();
        }
    }
}

/// Adds the scan summary only after sending the corresponding fitted rows.
pub(super) fn record_scan_result(trace: &Span, controls: &QueryExecutionControls, rows: usize) {
    if trace.is_disabled() || !trace.context().span().span_context().is_sampled() {
        return;
    }
    if let Some(scan) = ScanSummary::observed(controls, rows) {
        for field in scan.attributes() {
            trace.set_attribute(field.key, field.value);
        }
    }
}

/// The exact span and slow observation owned by a single Execute.
pub(super) struct ExecuteTrace<'a> {
    pub(super) span: &'a Span,
    pub(super) slow: Option<&'a mut SlowStatement>,
}

impl ExecuteTrace<'_> {
    pub(super) fn record_fitted(
        self,
        worker: Option<Duration>,
        scan: Option<(&QueryExecutionControls, usize)>,
    ) {
        if let Some((controls, rows)) = scan {
            record_scan_result(self.span, controls, rows);
        }
        if let Some(slow) = self.slow {
            if let Some(worker) = worker {
                slow.record_worker(worker, None);
            }
            if let Some((controls, rows)) = scan {
                slow.record_scan(controls, rows);
            }
        }
    }
}

/// The span of one extended Execute. Its operation is recorded once the portal
/// is resolved.
pub(super) fn execute_statement_span() -> Span {
    tracing::info_span!(
        target: "cassie::otel",
        "pgwire.execute",
        otel.kind = "server",
        otel.status_code = tracing::field::Empty,
        db.system.name = DB_SYSTEM_NAME,
        db.operation.name = tracing::field::Empty,
        db.response.status_code = tracing::field::Empty,
    )
}

#[derive(Debug)]
pub(super) struct CompletedStatement {
    span: Span,
    slow: Option<SlowStatement>,
}

impl CompletedStatement {
    pub(super) fn span(&self) -> Span {
        self.span.clone()
    }

    pub(super) fn resume_for_commit(&mut self) {
        if let Some(slow) = &mut self.slow {
            slow.resume_for_commit();
        }
    }

    pub(super) fn commit_finished(&mut self) {
        if let Some(slow) = &mut self.slow {
            slow.commit_finished();
        }
    }

    pub(super) fn finish(mut self, status: Option<&'static str>) {
        if let Some(mut slow) = self.slow.take() {
            if let Some(status) = status {
                slow.set_status(status);
            }
            slow.finish(&self.span);
        }
        finish_span(self.span);
    }
}

/// Spans of the statements the open transaction will commit.
#[derive(Debug, Default)]
pub(super) struct CommitTrace {
    /// The last statement of an implicit transaction, held open so its commit
    /// runs beneath it.
    awaiting: Option<CompletedStatement>,
    /// Earlier statements the same commit serves.
    earlier: Vec<SpanContext>,
    failed_execute: Option<CompletedStatement>,
}

impl CommitTrace {
    /// Links an explicit `COMMIT` to the statements it publishes.
    pub(super) fn link_commit(&mut self, commit: &Span, statement: &QueryStatement) {
        if !commit.is_disabled() && is_commit(statement) {
            self.link_earlier(commit);
        }
    }

    /// Ends `span`, or holds it when an implicit commit still has to run.
    pub(super) fn statement_finished(
        &mut self,
        span: Span,
        session: &CassieSession,
        succeeded: bool,
    ) {
        self.statement_finished_observed(span, None, session, succeeded);
    }

    pub(super) fn statement_finished_observed(
        &mut self,
        span: Span,
        mut slow: Option<SlowStatement>,
        session: &CassieSession,
        succeeded: bool,
    ) {
        if span.is_disabled() && slow.is_none() {
            return;
        }
        if let Some(slow) = &mut slow {
            slow.stop_response();
        }
        if let Some(previous) = self.awaiting.take() {
            self.remember(&previous.span);
            previous.finish(None);
        }
        if succeeded && session.is_transaction_active() && !session.is_transaction_failed() {
            if session.is_implicit_transaction() {
                self.awaiting = Some(CompletedStatement { span, slow });
                return;
            }
            self.remember(&span);
        } else {
            self.earlier.clear();
        }
        CompletedStatement { span, slow }.finish(None);
    }

    pub(super) fn defer_execute_failure(&mut self, span: Span, slow: Option<SlowStatement>) {
        self.failed_execute = Some(CompletedStatement { span, slow });
    }

    pub(super) fn finish_execute_failure(&mut self, session: &CassieSession) {
        if let Some(failed) = self.failed_execute.take() {
            self.statement_finished_observed(failed.span, failed.slow, session, false);
        }
    }

    /// The span an implicit commit belongs under, linked to the statements
    /// that share it. The caller finishes it after the commit.
    pub(super) fn take_for_commit(&mut self) -> Option<CompletedStatement> {
        let span = self.awaiting.take()?;
        self.link_earlier(&span.span);
        Some(span)
    }

    fn remember(&mut self, span: &Span) {
        if self.earlier.len() < MAX_LINKED_STATEMENTS {
            self.earlier
                .push(span.context().span().span_context().clone());
        }
    }

    fn link_earlier(&mut self, span: &Span) {
        for context in self.earlier.drain(..) {
            span.add_link(context);
        }
    }
}

fn is_commit(statement: &QueryStatement) -> bool {
    matches!(
        statement,
        QueryStatement::Transaction(transaction)
            if matches!(transaction.action, TransactionAction::Commit)
    )
}

/// A closed set of keywords. Object names and SQL text never reach it.
pub(super) fn operation_name(statement: &QueryStatement) -> &'static str {
    use QueryStatement as Q;
    match statement {
        Q::Explain(_) => "EXPLAIN",
        Q::Select(_) => "SELECT",
        Q::Show(_) => "SHOW",
        Q::Set(_) => "SET",
        Q::Copy(_) => "COPY",
        Q::Insert(_) => "INSERT",
        Q::Update(_) => "UPDATE",
        Q::Delete(_) => "DELETE",
        Q::Truncate(_) => "TRUNCATE",
        Q::Merge(_) => "MERGE",
        Q::Transaction(transaction) => transaction_operation(&transaction.action),
        Q::SessionObject(object) => session_object_operation(object),
        Q::CreateTable(_) => "CREATE TABLE",
        Q::DropTable(_) => "DROP TABLE",
        Q::AlterTable(alter) => alter.command_tag(),
        Q::CreateSequence(_) => "CREATE SEQUENCE",
        Q::AlterSequence(_) => "ALTER SEQUENCE",
        Q::DropSequence(_) => "DROP SEQUENCE",
        Q::CreateDatabase(_) => "CREATE DATABASE",
        Q::DropDatabase(_) => "DROP DATABASE",
        Q::CreateSchema(_) => "CREATE SCHEMA",
        Q::DropSchema(_) => "DROP SCHEMA",
        Q::AlterSchema(_) => "ALTER SCHEMA",
        Q::CommentOn(_) => "COMMENT",
        Q::CreateView(_) => "CREATE VIEW",
        Q::DropView(_) => "DROP VIEW",
        Q::CreateRole(_) => "CREATE ROLE",
        Q::AlterRole(_) => "ALTER ROLE",
        Q::DropRole(_) => "DROP ROLE",
        Q::GrantDatabaseConnect(_) => "GRANT",
        Q::RevokeDatabaseConnect(_) => "REVOKE",
        Q::CreateIndex(_) => "CREATE INDEX",
        Q::DropIndex(_) => "DROP INDEX",
        Q::AlterIndex(_) => "ALTER INDEX",
        Q::Reindex(_) => "REINDEX",
        Q::CreateRollup(_) => "CREATE ROLLUP",
        Q::RefreshRollup(_) => "REFRESH ROLLUP",
        Q::DropRollup(_) => "DROP ROLLUP",
        Q::CreateMaterializedProjection(_) => "CREATE MATERIALIZED PROJECTION",
        Q::RefreshMaterializedProjection(_) => "REFRESH MATERIALIZED PROJECTION",
        Q::DropMaterializedProjection(_) | Q::DropMaterializedProjectionVersion(_) => {
            "DROP MATERIALIZED PROJECTION"
        }
        Q::AlterMaterializedProjection(_) => "ALTER MATERIALIZED PROJECTION",
        Q::CreateMaterializedView(_) => "CREATE MATERIALIZED VIEW",
        Q::RefreshMaterializedView(_) => "REFRESH MATERIALIZED VIEW",
        Q::DropMaterializedView(_) => "DROP MATERIALIZED VIEW",
        Q::RenameMaterializedView(_) => "ALTER MATERIALIZED VIEW",
        Q::VerifyProjection(_) => "VERIFY PROJECTION",
        Q::DiffProjection(_) => "DIFF PROJECTION",
        Q::CompareProjection(_) => "COMPARE PROJECTION",
        Q::PlanRepairProjection(_) => "PLAN REPAIR PROJECTION",
        Q::RepairProjection(_) => "REPAIR PROJECTION",
        Q::CreateRetentionPolicy(_) => "CREATE RETENTION POLICY",
        Q::AlterRetentionPolicy(_) => "ALTER RETENTION POLICY",
        Q::DropRetentionPolicy(_) => "DROP RETENTION POLICY",
        Q::EnforceRetentionPolicy(_) => "ENFORCE RETENTION POLICY",
        Q::CreateFunction(_) => "CREATE FUNCTION",
        Q::DropFunction(_) => "DROP FUNCTION",
        Q::CreateProcedure(_) => "CREATE PROCEDURE",
        Q::DropProcedure(_) => "DROP PROCEDURE",
        Q::CallProcedure(_) => "CALL",
        Q::Extension(extension) => extension_operation(&extension.action),
        Q::Type(statement) => type_operation(&statement.action),
        Q::PropertyGraph(graph) => graph.action.command_tag(),
    }
}

fn transaction_operation(action: &TransactionAction) -> &'static str {
    match action {
        TransactionAction::Begin => "BEGIN",
        TransactionAction::Commit => "COMMIT",
        TransactionAction::Rollback | TransactionAction::RollbackTo { .. } => "ROLLBACK",
        TransactionAction::Savepoint { .. } => "SAVEPOINT",
        TransactionAction::Release { .. } => "RELEASE",
    }
}

fn session_object_operation(object: &SessionObjectStatement) -> &'static str {
    use SessionObjectStatement as S;
    match object {
        S::Discard(_) => "DISCARD",
        S::Prepare(_) => "PREPARE",
        S::Execute(_) => "EXECUTE",
        S::Deallocate(_) => "DEALLOCATE",
        S::DeclareCursor(_) => "DECLARE",
        S::Fetch(_) => "FETCH",
        S::CloseCursor(_) => "CLOSE",
        S::Unlisten => "UNLISTEN",
        S::LockTables(_) => "LOCK TABLE",
        S::Do(_) => "DO",
        S::SetSessionAuthorization(_) => "SET",
        S::ResetSessionAuthorization => "RESET",
        S::SetConstraints(_) => "SET CONSTRAINTS",
    }
}

fn extension_operation(action: &ExtensionAction) -> &'static str {
    match action {
        ExtensionAction::Create { .. } => "CREATE EXTENSION",
        ExtensionAction::SetSchema { .. } | ExtensionAction::Update { .. } => "ALTER EXTENSION",
        ExtensionAction::Drop { .. } => "DROP EXTENSION",
    }
}

fn type_operation(action: &TypeAction) -> &'static str {
    match action {
        TypeAction::Create { .. } | TypeAction::CreateEnum { .. } => "CREATE TYPE",
        TypeAction::Alter { .. } => "ALTER TYPE",
        TypeAction::Drop { .. } => "DROP TYPE",
        TypeAction::Domain(DomainAction::Create { .. }) => "CREATE DOMAIN",
        TypeAction::Domain(DomainAction::Alter { .. }) => "ALTER DOMAIN",
        TypeAction::Domain(DomainAction::Drop { .. }) => "DROP DOMAIN",
    }
}

/// Refs #1614.
#[cfg(test)]
#[test]
fn should_finish_terminal_diagnostics_when_the_error_frame_attempt_returns() {
    use std::cell::Cell;
    use std::future::{poll_fn, Future};
    use std::pin::pin;
    use std::task::Poll;

    // Arrange
    let ready = Cell::new(false);
    let finished = Cell::new(false);
    let attempt = poll_fn(|_| {
        if ready.get() {
            Poll::Ready(Err::<(), _>(std::io::ErrorKind::BrokenPipe))
        } else {
            Poll::Pending
        }
    });

    // Act
    let mut terminal = pin!(after_terminal_write(attempt, || finished.set(true)));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (pending, completed_early, result) = runtime.block_on(async {
        let pending = poll_fn(|context| Poll::Ready(terminal.as_mut().poll(context))).await;
        let completed_early = finished.get();
        ready.set(true);
        (pending, completed_early, terminal.await)
    });

    // Assert
    assert!(pending.is_pending());
    assert!(!completed_early);
    assert_eq!(result, Err(std::io::ErrorKind::BrokenPipe));
    assert!(finished.get());
}

/// Refs #1614.
#[test]
fn should_include_only_a_plain_collection_given_explicit_summary_opt_in() {
    // Arrange
    let parse = |sql: &str| crate::sql::parse_statement(sql).unwrap().statement;
    let direct = parse("SELECT id FROM orders WHERE token = 'private_literal'");
    let alias = parse("SELECT o.id FROM orders o");
    let quoted = parse(r#"SELECT id FROM "private table""#);
    let values = parse("SELECT 'private_literal'");

    // Act
    let default = summary(&direct, false);
    let enabled = summary(&direct, true);
    let omitted = [alias, quoted, values].map(|statement| summary(&statement, true));

    // Assert
    assert_eq!(default, "SELECT");
    assert_eq!(enabled, "SELECT orders");
    assert_eq!(omitted, ["SELECT", "SELECT", "SELECT"]);
}
