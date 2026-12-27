use crate::app::{Cassie, CassieSession};
use crate::sql::ast::{ExtensionAction, QueryStatement, TransactionAction, TypeAction};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;

mod catalog;
mod owned;
pub(crate) use catalog::AdmittedCatalog;
pub use owned::{RestQueryExplainResponse, RestQueryResult};

#[cfg(test)]
mod owned_tests;

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryExecuteRequest {
    pub sql: String,
    pub operation_id: Option<uuid::Uuid>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryValidateRequest {
    pub sql: String,
    pub operation_id: Option<uuid::Uuid>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryExplainRequest {
    pub sql: String,
    pub operation_id: Option<uuid::Uuid>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RestColumnMeta {
    pub name: String,
    pub data_type: String,
    pub type_oid: i64,
    pub typlen: i16,
    pub atttypmod: i32,
    pub format_code: i16,
    pub nullable: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QueryValidateResponse {
    pub valid: bool,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<RestColumnMeta>>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QuerySchemaResponse {
    pub sections: Vec<QuerySchemaSection>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QuerySchemaSection {
    pub id: String,
    pub label: String,
    pub items: Vec<QuerySchemaItem>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QuerySchemaItem {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub database: String,
    pub schema: String,
    pub name: String,
    pub columns: Vec<QuerySchemaColumn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub struct QuerySchemaColumn {
    pub id: String,
    pub name: String,
    pub data_type: String,
    pub primary_key: bool,
}

/// # Errors
///
/// Returns an error when the request body is invalid or SQL execution fails.
pub fn execute(cassie: &Cassie, user: &str, body: &[u8]) -> Result<RestQueryResult, CassieError> {
    let session = cassie.create_session(user, None);
    execute_with_session(cassie, &session, body)
}

pub(crate) fn execute_with_session(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
) -> Result<RestQueryResult, CassieError> {
    execute_with_session_and_cancellation(cassie, session, body, &QueryCancellationHandle::new())
}

#[doc(hidden)]
pub fn execute_with_session_and_cancellation(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
    cancellation: &QueryCancellationHandle,
) -> Result<RestQueryResult, CassieError> {
    execute_converted(cassie, session, body, cancellation, |result, _| Ok(result))
}

pub(crate) fn execute_converted<T>(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
    cancellation: &QueryCancellationHandle,
    convert: impl FnOnce(RestQueryResult, &QueryExecutionControls) -> Result<T, CassieError>,
) -> Result<T, CassieError> {
    let request: QueryExecuteRequest =
        serde_json::from_slice(body).map_err(|error| CassieError::Parse(error.to_string()))?;
    // Let the execution entry point apply its usual privilege and unsupported
    // statement checks before parsing commands such as COPY TO STDOUT.
    if cassie_runtime::error::unsupported_sql_error(&request.sql).is_none() {
        let parsed = cassie.parse_statement_for_session(Some(session), &request.sql)?;
        check_request_scope(&parsed.statement)?;
    }
    cassie.execute_sql_with_cancellation_converted(
        session,
        request.sql.as_str(),
        Vec::new(),
        cancellation,
        |result, controls| {
            let result = RestQueryResult::try_from_result_with_controls(result, controls)?;
            convert(result, controls)
        },
    )
}

fn check_request_scope(statement: &QueryStatement) -> Result<(), CassieError> {
    match statement {
        QueryStatement::Transaction(statement)
            if matches!(
                statement.action,
                TransactionAction::Savepoint { .. }
                    | TransactionAction::RollbackTo { .. }
                    | TransactionAction::Release { .. }
            ) =>
        {
            Err(CassieError::savepoint_outside_transaction(
                transaction_command_name(&statement.action),
            ))
        }
        QueryStatement::Transaction(_)
        | QueryStatement::Set(_)
        | QueryStatement::SessionObject(_) => Err(CassieError::Unsupported(
            "REST query requests cannot persist session state across requests".to_owned(),
        )),
        _ => Ok(()),
    }
}

/// # Errors
///
/// Returns an error when the request body is invalid or SQL validation fails.
pub fn validate(cassie: &Cassie, body: &[u8]) -> Result<QueryValidateResponse, CassieError> {
    let session = cassie.create_session(cassie.default_network_user(), None);
    validate_with_session(cassie, &session, body)
}

pub(crate) fn validate_with_session(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
) -> Result<QueryValidateResponse, CassieError> {
    validate_with_session_and_cancellation(cassie, session, body, &QueryCancellationHandle::new())
}

pub(crate) fn validate_with_session_and_cancellation(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
    cancellation: &QueryCancellationHandle,
) -> Result<QueryValidateResponse, CassieError> {
    let request: QueryValidateRequest =
        serde_json::from_slice(body).map_err(|error| CassieError::Parse(error.to_string()))?;
    if cancellation.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    let parsed = cassie.parse_statement_for_session(Some(session), request.sql.as_str())?;
    session.authorize_statement(&parsed.statement)?;
    cassie.authorize_role_object_access(session, &parsed.statement)?;
    let command = command_name(&parsed.statement).to_string();
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let columns = cassie
        .describe_parsed_statement_for_session(session, parsed, fingerprint, &[])?
        .into_iter()
        .map(RestColumnMeta::from)
        .collect();

    if cancellation.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    Ok(QueryValidateResponse {
        valid: true,
        command,
        columns: Some(columns),
    })
}

/// # Errors
///
/// Returns an error when the request body is invalid or SQL planning fails.
pub fn explain(
    cassie: &Cassie,
    user: &str,
    body: &[u8],
) -> Result<RestQueryExplainResponse, CassieError> {
    let session = cassie.create_session(user, None);
    explain_with_session(cassie, &session, body)
}

pub(crate) fn explain_with_session(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
) -> Result<RestQueryExplainResponse, CassieError> {
    explain_with_session_and_cancellation(cassie, session, body, &QueryCancellationHandle::new())
}

pub(crate) fn explain_with_session_and_cancellation(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
    cancellation: &QueryCancellationHandle,
) -> Result<RestQueryExplainResponse, CassieError> {
    explain_converted(cassie, session, body, cancellation, |result, _| Ok(result))
}

pub(crate) fn explain_converted<T>(
    cassie: &Cassie,
    session: &CassieSession,
    body: &[u8],
    cancellation: &QueryCancellationHandle,
    convert: impl FnOnce(RestQueryExplainResponse, &QueryExecutionControls) -> Result<T, CassieError>,
) -> Result<T, CassieError> {
    let request: QueryExplainRequest =
        serde_json::from_slice(body).map_err(|error| CassieError::Parse(error.to_string()))?;
    cassie.explain_sql_with_cancellation_converted(
        session,
        request.sql.as_str(),
        Vec::new(),
        cancellation,
        |result, controls| {
            let result = RestQueryExplainResponse::try_from_output_with_controls(result, controls)?;
            convert(result, controls)
        },
    )
}

#[must_use]
///
/// # Panics
///
/// Panics when persisted catalog object names violate the canonical
/// `database.schema.name` invariant.
pub fn schema(cassie: &Cassie) -> QuerySchemaResponse {
    let limits = crate::config::CassieRuntimeLimits {
        query_memory_budget_bytes: usize::MAX,
        query_timeout_ms: 0,
        ..crate::config::CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    catalog::project(cassie, None, &controls)
        .expect("catalog metadata must use canonical relation names")
        .value
}

pub(crate) fn schema_with_session(
    cassie: &Cassie,
    session: &CassieSession,
    controls: &QueryExecutionControls,
) -> Result<AdmittedCatalog, CassieError> {
    catalog::project(cassie, Some(session), controls)
}

fn command_name(statement: &QueryStatement) -> &'static str {
    match statement {
        QueryStatement::Explain(_) => "EXPLAIN",
        QueryStatement::Select(_) => "SELECT",
        QueryStatement::Show(_) => "SHOW",
        QueryStatement::Set(statement) => {
            match statement.action {
                crate::sql::ast::SettingAction::Set
                | crate::sql::ast::SettingAction::SetDefault => "SET",
                crate::sql::ast::SettingAction::Reset
                | crate::sql::ast::SettingAction::ResetAll => "RESET",
            }
        }
        QueryStatement::Copy(_) => "COPY",
        QueryStatement::Insert(_) => "INSERT",
        QueryStatement::Update(_) => "UPDATE",
        QueryStatement::Delete(_) => "DELETE",
        QueryStatement::Truncate(_) => "TRUNCATE TABLE",
        QueryStatement::Merge(_) => "MERGE",
        QueryStatement::Transaction(statement) => transaction_command_name(&statement.action),
        QueryStatement::SessionObject(statement) => statement.command_name(),
        QueryStatement::CreateTable(_) => "CREATE TABLE",
        QueryStatement::DropTable(_) => "DROP TABLE",
        QueryStatement::AlterTable(alter) => alter.command_tag(),
        QueryStatement::CreateSequence(_) => "CREATE SEQUENCE",
        QueryStatement::AlterSequence(_) => "ALTER SEQUENCE",
        QueryStatement::DropSequence(_) => "DROP SEQUENCE",
        QueryStatement::CreateDatabase(_) => "CREATE DATABASE",
        QueryStatement::DropDatabase(_) => "DROP DATABASE",
        QueryStatement::CreateSchema(_) => "CREATE SCHEMA",
        QueryStatement::CreateView(_) => "CREATE VIEW",
        QueryStatement::DropView(_) => "DROP VIEW",
        QueryStatement::CreateRole(_) => "CREATE ROLE",
        QueryStatement::AlterRole(_) => "ALTER ROLE",
        QueryStatement::DropRole(_) => "DROP ROLE",
        QueryStatement::CommentOn(_) => "COMMENT",
        QueryStatement::GrantDatabaseConnect(_) => "GRANT",
        QueryStatement::RevokeDatabaseConnect(_) => "REVOKE",
        QueryStatement::CreateIndex(_) => "CREATE INDEX",
        QueryStatement::DropIndex(_) => "DROP INDEX",
        QueryStatement::AlterIndex(_) => "ALTER INDEX",
        QueryStatement::Reindex(_) => "REINDEX",
        QueryStatement::CreateRollup(_) => "CREATE ROLLUP",
        QueryStatement::RefreshRollup(_) => "REFRESH ROLLUP",
        QueryStatement::DropRollup(_) => "DROP ROLLUP",
        QueryStatement::CreateMaterializedProjection(_) => "CREATE MATERIALIZED PROJECTION",
        QueryStatement::RefreshMaterializedProjection(_) => "REFRESH MATERIALIZED PROJECTION",
        QueryStatement::DropMaterializedProjection(_) => "DROP MATERIALIZED PROJECTION",
        QueryStatement::CreateMaterializedView(_) => "CREATE MATERIALIZED VIEW",
        QueryStatement::RefreshMaterializedView(_) => "REFRESH MATERIALIZED VIEW",
        QueryStatement::DropMaterializedView(_) => "DROP MATERIALIZED VIEW",
        QueryStatement::RenameMaterializedView(_) => "ALTER MATERIALIZED VIEW",
        QueryStatement::AlterMaterializedProjection(_) => "ALTER MATERIALIZED PROJECTION",
        QueryStatement::DropMaterializedProjectionVersion(_) => {
            "DROP MATERIALIZED PROJECTION VERSION"
        }
        QueryStatement::VerifyProjection(_) => "VERIFY PROJECTION",
        QueryStatement::DiffProjection(_) => "DIFF PROJECTION",
        QueryStatement::CompareProjection(_) => "COMPARE PROJECTION",
        QueryStatement::PlanRepairProjection(_) => "PLAN REPAIR PROJECTION",
        QueryStatement::RepairProjection(_) => "REPAIR PROJECTION",
        QueryStatement::CreateRetentionPolicy(_) => "CREATE RETENTION POLICY",
        QueryStatement::AlterRetentionPolicy(_) => "ALTER RETENTION POLICY",
        QueryStatement::DropRetentionPolicy(_) => "DROP RETENTION POLICY",
        QueryStatement::EnforceRetentionPolicy(_) => "ENFORCE RETENTION POLICY",
        QueryStatement::CreateFunction(_) => "CREATE FUNCTION",
        QueryStatement::DropFunction(_) => "DROP FUNCTION",
        QueryStatement::CreateProcedure(_) => "CREATE PROCEDURE",
        QueryStatement::DropProcedure(_) => "DROP PROCEDURE",
        QueryStatement::CallProcedure(_) => "CALL",
        QueryStatement::DropSchema(_) => "DROP SCHEMA",
        QueryStatement::AlterSchema(_) => "ALTER SCHEMA",
        QueryStatement::PropertyGraph(statement) => statement.action.command_tag(),
        QueryStatement::Type(statement) => match &statement.action {
            TypeAction::Create { .. } | TypeAction::CreateEnum { .. } => "CREATE TYPE",
            TypeAction::Drop { .. } => "DROP TYPE",
            TypeAction::Alter { .. } => "ALTER TYPE",
            TypeAction::Domain(action) => action.command_tag(),
        },
        QueryStatement::Extension(statement) => match &statement.action {
            ExtensionAction::Create { .. } => "CREATE EXTENSION",
            ExtensionAction::SetSchema { .. } | ExtensionAction::Update { .. } => "ALTER EXTENSION",
            ExtensionAction::Drop { .. } => "DROP EXTENSION",
        },
    }
}

fn transaction_command_name(action: &TransactionAction) -> &'static str {
    match action {
        TransactionAction::Begin => "BEGIN",
        TransactionAction::Commit => "COMMIT",
        TransactionAction::Rollback => "ROLLBACK",
        TransactionAction::Savepoint { .. } => "SAVEPOINT",
        TransactionAction::RollbackTo { .. } => "ROLLBACK TO SAVEPOINT",
        TransactionAction::Release { .. } => "RELEASE SAVEPOINT",
    }
}

impl From<ColumnMeta> for RestColumnMeta {
    fn from(column: ColumnMeta) -> Self {
        Self {
            name: column.name,
            data_type: column.data_type,
            type_oid: column.type_oid,
            typlen: column.typlen,
            atttypmod: column.atttypmod,
            format_code: column.format_code,
            nullable: column.nullable,
        }
    }
}

fn rest_json_conversion_error(error: &'static str) -> CassieError {
    CassieError::Execution(format!("REST query result {error}"))
}

#[cfg(test)]
mod tests {
    use super::RestQueryResult;
    use crate::types::Value;
    use cassie_runtime::QueryResult;

    #[test]
    fn should_bound_rest_json_row_storage_by_reserved_shape() {
        // Arrange
        let shapes = [(1, 2), (3, 3), (8193, 2), (1, 8193)];

        // Act
        let outputs = shapes.map(|(row_count, column_count)| {
            let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
                &crate::config::CassieRuntimeLimits::default(),
                std::time::Instant::now(),
            );
            let mut builder = QueryResult::try_builder(&controls).expect("result builder");
            for _ in 0..row_count {
                builder
                    .try_push_row(&vec![Value::Int64(1); column_count])
                    .expect("row");
            }
            builder.try_set_command("SELECT").expect("command");
            RestQueryResult::try_from(builder.finish().expect("managed result"))
                .expect("finite output")
        });

        // Assert
        for (output, (row_count, column_count)) in outputs.iter().zip(shapes) {
            assert_eq!(output.rows().len(), row_count);
            assert!(
                output.row_capacity() <= row_count,
                "outer row capacity exceeds the query reservation"
            );
            for row in output.rows() {
                assert_eq!(row.len(), column_count);
                assert!(
                    row.capacity() <= column_count,
                    "JSON column capacity exceeds the query reservation"
                );
            }
        }
    }
}
