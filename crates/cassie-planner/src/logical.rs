use cassie_core::types::{row_identity::is_row_identity_column, DataType};
use cassie_sql::ast::{
    AlterIndexStatement, AlterRetentionPolicyStatement, AlterRoleStatement, AlterSchemaStatement,
    AlterTableOperation, AlterTableStatement, BinaryOp, CatalogStatementRef, CommentOnStatement,
    CommonTableExpression, CreateDatabaseStatement, CreateFunctionStatement, CreateIndexStatement,
    CreateProcedureStatement, CreateRoleStatement, CreateSchemaStatement, CreateTableStatement,
    CreateViewStatement, DatabaseConnectPrivilegeStatement, DeleteStatement, DropDatabaseStatement,
    DropFunctionStatement, DropIndexStatement, DropMaterializedProjectionStatement,
    DropProcedureStatement, DropRetentionPolicyStatement, DropRoleStatement, DropRollupStatement,
    DropSchemaStatement, DropTableStatement, DropViewStatement, EnforceRetentionPolicyStatement,
    Expr, ExtensionStatement, IdentifierPath, InsertStatement, OrderExpr, ProjectionStatementRef,
    QuerySource, QueryStatement, RefreshRollupStatement, ReindexStatement, ReindexTarget,
    RetentionStatementRef, RuntimeStatementRef, SelectItem, SelectStatement, SetStatement,
    ShowStatement, StatementRouteRef, SubqueryKind, TypeStatement, UpdateStatement,
    VerifyProjectionStatement,
};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct LogicalPlan<A = ()> {
    pub command: Option<LogicalCommand<A>>,
    pub source: QuerySource<A>,
    pub collection: String,
    pub ctes: Vec<CommonTableExpression<A>>,
    pub distinct: bool,
    pub distinct_on: Vec<Expr<A>>,
    pub projection: Vec<SelectItem<A>>,
    pub filter: Option<Expr<A>>,
    pub group_by: Vec<Expr<A>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grouping_subtotal: bool,
    pub having: Option<Expr<A>>,
    pub order: Vec<OrderExpr<A>>,
    pub limit: Option<Expr<A>>,
    pub offset: Option<Expr<A>>,
    pub set: Option<Box<cassie_sql::ast::SelectSet<A>>>,
}

impl<A> LogicalPlan<A> {
    /// Returns the known finite bound without evaluating bound parameters.
    #[must_use]
    pub fn limit_value(&self) -> Option<i64> {
        constant_bound(self.limit.as_ref())
    }

    /// Returns the known finite offset without evaluating bound parameters.
    #[must_use]
    pub fn offset_value(&self) -> Option<i64> {
        constant_bound(self.offset.as_ref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum LogicalCommand<A = ()> {
    CommentOn(CommentOnStatement),
    CreateTable(CreateTableStatement<A>),
    DropTable(DropTableStatement),
    AlterTable(AlterTableStatement<A>),
    CreateSequence(cassie_sql::ast::CreateSequenceStatement),
    AlterSequence(cassie_sql::ast::AlterSequenceStatement),
    DropSequence(cassie_sql::ast::DropSequenceStatement),
    CreateDatabase(CreateDatabaseStatement),
    DropDatabase(DropDatabaseStatement),
    CreateRole(CreateRoleStatement),
    AlterRole(AlterRoleStatement),
    DropRole(DropRoleStatement),
    GrantDatabaseConnect(DatabaseConnectPrivilegeStatement),
    RevokeDatabaseConnect(DatabaseConnectPrivilegeStatement),
    CreateFunction(CreateFunctionStatement),
    DropFunction(DropFunctionStatement),
    CreateProcedure(CreateProcedureStatement),
    DropProcedure(DropProcedureStatement),
    CreateSchema(CreateSchemaStatement),
    DropSchema(DropSchemaStatement),
    AlterSchema(AlterSchemaStatement),
    CreateView(CreateViewStatement),
    DropView(DropViewStatement),
    CreateIndex(CreateIndexStatement<A>),
    DropIndex(DropIndexStatement),
    AlterIndex(AlterIndexStatement),
    Reindex(ReindexStatement),
    CreateRollup(cassie_sql::ast::CreateRollupStatement<A>),
    RefreshRollup(RefreshRollupStatement),
    DropRollup(DropRollupStatement),
    CreateMaterializedProjection(cassie_sql::ast::CreateMaterializedProjectionStatement),
    RefreshMaterializedProjection(cassie_sql::ast::RefreshMaterializedProjectionStatement),
    DropMaterializedProjection(DropMaterializedProjectionStatement),
    CreateMaterializedView(cassie_sql::ast::CreateMaterializedViewStatement),
    RefreshMaterializedView(cassie_sql::ast::RefreshMaterializedViewStatement),
    DropMaterializedView(cassie_sql::ast::DropMaterializedViewStatement),
    RenameMaterializedView(cassie_sql::ast::RenameMaterializedViewStatement),
    AlterMaterializedProjection(cassie_sql::ast::AlterMaterializedProjectionStatement),
    DropMaterializedProjectionVersion(cassie_sql::ast::DropMaterializedProjectionVersionStatement),
    VerifyProjection(VerifyProjectionStatement),
    DiffProjection(cassie_sql::ast::DiffProjectionStatement),
    CompareProjection(cassie_sql::ast::CompareProjectionStatement),
    PlanRepairProjection(cassie_sql::ast::PlanRepairProjectionStatement),
    RepairProjection(cassie_sql::ast::RepairProjectionStatement),
    CreateRetentionPolicy(cassie_sql::ast::CreateRetentionPolicyStatement),
    AlterRetentionPolicy(AlterRetentionPolicyStatement),
    DropRetentionPolicy(DropRetentionPolicyStatement),
    EnforceRetentionPolicy(EnforceRetentionPolicyStatement),
    CallProcedure(cassie_sql::ast::CallProcedureStatement<A>),
    Extension(ExtensionStatement),
    Type(TypeStatement),
    PropertyGraph(cassie_sql::ast::PropertyGraphStatement),
    Show(ShowStatement),
    Set(SetStatement),
    Copy(cassie_sql::ast::CopyStatement),
    Insert(InsertStatement<A>),
    Update(UpdateStatement<A>),
    Delete(DeleteStatement<A>),
    Truncate(cassie_sql::ast::TruncateStatement),
    Merge(Box<cassie_sql::ast::MergeStatement<A>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogicalPlanError {
    Planner(String),
    Unsupported(String),
}

impl fmt::Display for LogicalPlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Planner(message) | Self::Unsupported(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for LogicalPlanError {}

/// Construct a logical plan from a syntax statement with any SQL AST attachment.
///
/// # Errors
///
/// Returns a planner or unsupported-command error when the statement cannot be planned.
pub fn plan<A: Clone>(statement: &QueryStatement<A>) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement.route() {
        StatementRouteRef::Runtime(statement) => plan_runtime_statement(statement),
        StatementRouteRef::Catalog(statement) => plan_catalog_statement(statement),
        StatementRouteRef::Projection(statement) => plan_projection_statement(statement),
        StatementRouteRef::Retention(statement) => plan_retention_statement(statement),
    }
}

fn plan_runtime_statement<A: Clone>(
    statement: RuntimeStatementRef<'_, A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement {
        RuntimeStatementRef::Explain(_) => Err(LogicalPlanError::Planner(
            "EXPLAIN is handled before logical planning".to_string(),
        )),
        RuntimeStatementRef::Select(select) => plan_select(select),
        RuntimeStatementRef::Show(statement) => Ok(single_row_command_plan(LogicalCommand::Show(
            statement.clone(),
        ))),
        RuntimeStatementRef::Set(statement) => Ok(single_row_command_plan(LogicalCommand::Set(
            statement.clone(),
        ))),
        RuntimeStatementRef::Copy(statement) => plan_table_command(
            &statement.table,
            "COPY requires a target table",
            LogicalCommand::Copy(statement.clone()),
        ),
        RuntimeStatementRef::Insert(statement) => plan_table_command(
            &statement.table,
            "INSERT requires a target table",
            LogicalCommand::Insert(statement.clone()),
        ),
        RuntimeStatementRef::Update(statement) => plan_table_command(
            &statement.table,
            "UPDATE requires a target table",
            LogicalCommand::Update(statement.clone()),
        ),
        RuntimeStatementRef::Delete(statement) => plan_table_command(
            &statement.table,
            "DELETE requires a target table",
            LogicalCommand::Delete(statement.clone()),
        ),
        RuntimeStatementRef::Truncate(statement) => plan_table_command(
            &statement.tables.first().map_or_default(ToString::to_string),
            "TRUNCATE requires a target table",
            LogicalCommand::Truncate(statement.clone()),
        ),
        RuntimeStatementRef::Merge(statement) => plan_table_command(
            &statement.table,
            "MERGE requires a target table",
            LogicalCommand::Merge(Box::new(statement.clone())),
        ),
        RuntimeStatementRef::Transaction(_) => Err(LogicalPlanError::Planner(
            "transaction control statements are handled by the session runtime".into(),
        )),
        RuntimeStatementRef::SessionObject(_) => Err(LogicalPlanError::Planner(
            "session object statements are handled by the session runtime".into(),
        )),
    }
}

fn plan_catalog_statement<A: Clone>(
    statement: CatalogStatementRef<'_, A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement {
        CatalogStatementRef::CommentOn(statement) => plan_named_command(
            statement.object.as_str(),
            "COMMENT ON requires an object name",
            LogicalCommand::CommentOn(statement.clone()),
        ),
        CatalogStatementRef::CreateTable(statement) => plan_create_table(statement),
        CatalogStatementRef::DropTable(statement) => plan_table_command(
            &statement.table,
            "DROP TABLE requires a table name",
            LogicalCommand::DropTable(statement.clone()),
        ),
        CatalogStatementRef::AlterTable(statement) => plan_alter_table(statement),
        CatalogStatementRef::CreateSequence(statement) => plan_named_command(
            &statement.name,
            "CREATE SEQUENCE requires a name",
            LogicalCommand::CreateSequence(statement.clone()),
        ),
        CatalogStatementRef::AlterSequence(statement) => plan_named_command(
            &statement.name,
            "ALTER SEQUENCE requires a name",
            LogicalCommand::AlterSequence(statement.clone()),
        ),
        CatalogStatementRef::DropSequence(statement) => plan_named_command(
            &statement.name,
            "DROP SEQUENCE requires a name",
            LogicalCommand::DropSequence(statement.clone()),
        ),
        CatalogStatementRef::CreateDatabase(statement) => plan_named_command(
            &statement.name,
            "CREATE DATABASE requires a name",
            LogicalCommand::CreateDatabase(statement.clone()),
        ),
        CatalogStatementRef::DropDatabase(statement) => plan_named_command(
            &statement.name,
            "DROP DATABASE requires a name",
            LogicalCommand::DropDatabase(statement.clone()),
        ),
        CatalogStatementRef::CreateSchema(statement) => plan_named_command(
            &statement.schema,
            "CREATE SCHEMA requires a name",
            LogicalCommand::CreateSchema(statement.clone()),
        ),
        CatalogStatementRef::DropSchema(statement) => plan_named_command(
            &statement.schema,
            "DROP SCHEMA requires a schema name",
            LogicalCommand::DropSchema(statement.clone()),
        ),
        CatalogStatementRef::AlterSchema(statement) => plan_named_command(
            &statement.schema,
            "ALTER SCHEMA requires a schema name",
            LogicalCommand::AlterSchema(statement.clone()),
        ),
        CatalogStatementRef::CreateView(statement) => plan_create_view(statement),
        CatalogStatementRef::DropView(statement) => plan_drop_view(statement),
        CatalogStatementRef::CreateRole(statement) => plan_role_command(
            &statement.name,
            "CREATE ROLE requires a name",
            LogicalCommand::CreateRole(statement.clone()),
        ),
        CatalogStatementRef::AlterRole(statement) => plan_role_command(
            &statement.name,
            "ALTER ROLE requires a name",
            LogicalCommand::AlterRole(statement.clone()),
        ),
        CatalogStatementRef::DropRole(statement) => plan_drop_role(statement),
        CatalogStatementRef::GrantDatabaseConnect(statement) => {
            plan_database_connect_command(statement, true)
        }
        CatalogStatementRef::RevokeDatabaseConnect(statement) => {
            plan_database_connect_command(statement, false)
        }
        CatalogStatementRef::CreateFunction(_)
        | CatalogStatementRef::DropFunction(_)
        | CatalogStatementRef::CreateProcedure(_)
        | CatalogStatementRef::DropProcedure(_)
        | CatalogStatementRef::CallProcedure(_)
        | CatalogStatementRef::Extension(_)
        | CatalogStatementRef::Type(_)
        | CatalogStatementRef::PropertyGraph(_) => plan_procedure_statement(statement),
        CatalogStatementRef::CreateIndex(_)
        | CatalogStatementRef::DropIndex(_)
        | CatalogStatementRef::AlterIndex(_)
        | CatalogStatementRef::Reindex(_) => plan_index_statement(statement),
    }
}

fn plan_index_statement<A: Clone>(
    statement: CatalogStatementRef<'_, A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement {
        CatalogStatementRef::CreateIndex(statement) => plan_create_index(statement),
        CatalogStatementRef::DropIndex(statement) => plan_drop_index(statement),
        CatalogStatementRef::AlterIndex(statement) => plan_alter_index(statement),
        CatalogStatementRef::Reindex(statement) => plan_reindex(statement),
        _ => unreachable!("statement should be an index command"),
    }
}

fn plan_procedure_statement<A: Clone>(
    statement: CatalogStatementRef<'_, A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement {
        CatalogStatementRef::CreateFunction(statement) => plan_named_command(
            &statement.name,
            "CREATE FUNCTION requires a name",
            LogicalCommand::CreateFunction(statement.clone()),
        ),
        CatalogStatementRef::DropFunction(statement) => plan_named_command(
            statement
                .routines
                .first()
                .map_or("", |routine| routine.name.as_str()),
            "DROP FUNCTION requires a name",
            LogicalCommand::DropFunction(statement.clone()),
        ),
        CatalogStatementRef::Extension(statement) => plan_named_command(
            statement.name(),
            "EXTENSION requires a name",
            LogicalCommand::Extension(statement.clone()),
        ),
        CatalogStatementRef::Type(statement) => plan_named_command(
            statement.name(),
            "TYPE requires a name",
            LogicalCommand::Type(statement.clone()),
        ),
        CatalogStatementRef::PropertyGraph(statement) => plan_named_command(
            statement.name(),
            "PROPERTY GRAPH requires a name",
            LogicalCommand::PropertyGraph(statement.clone()),
        ),
        CatalogStatementRef::CreateProcedure(statement) => plan_named_command(
            &statement.name,
            "CREATE PROCEDURE requires a name",
            LogicalCommand::CreateProcedure(statement.clone()),
        ),
        CatalogStatementRef::DropProcedure(statement) => plan_named_command(
            statement
                .routines
                .first()
                .map_or("", |routine| routine.name.as_str()),
            "DROP PROCEDURE requires a name",
            LogicalCommand::DropProcedure(statement.clone()),
        ),
        CatalogStatementRef::CallProcedure(statement) => plan_named_command(
            &statement.name,
            "CALL requires a procedure name",
            LogicalCommand::CallProcedure(statement.clone()),
        ),
        _ => unreachable!("statement should be a routine, extension or type command"),
    }
}

fn plan_drop_view<A: Clone>(
    statement: &DropViewStatement,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    plan_named_command(
        &statement.name,
        "DROP VIEW requires a name",
        LogicalCommand::DropView(statement.clone()),
    )
}

fn plan_drop_role<A: Clone>(
    statement: &DropRoleStatement,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    plan_role_command(
        &statement.name,
        "DROP ROLE requires a name",
        LogicalCommand::DropRole(statement.clone()),
    )
}

fn plan_database_connect_command<A: Clone>(
    statement: &DatabaseConnectPrivilegeStatement,
    grant: bool,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    let (message, command) = if grant {
        (
            "GRANT CONNECT requires a role",
            LogicalCommand::GrantDatabaseConnect(statement.clone()),
        )
    } else {
        (
            "REVOKE CONNECT requires a role",
            LogicalCommand::RevokeDatabaseConnect(statement.clone()),
        )
    };
    plan_role_command(&statement.role, message, command)
}

fn plan_projection_statement<A: Clone>(
    statement: ProjectionStatementRef<'_, A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement {
        ProjectionStatementRef::CreateRollup(statement) => plan_named_command(
            &statement.name,
            "CREATE ROLLUP requires a name",
            LogicalCommand::CreateRollup(statement.clone()),
        ),
        ProjectionStatementRef::RefreshRollup(statement) => plan_named_command(
            &statement.name,
            "REFRESH ROLLUP requires a name",
            LogicalCommand::RefreshRollup(statement.clone()),
        ),
        ProjectionStatementRef::DropRollup(statement) => plan_named_command(
            &statement.name,
            "DROP ROLLUP requires a name",
            LogicalCommand::DropRollup(statement.clone()),
        ),
        ProjectionStatementRef::CreateMaterializedProjection(statement) => plan_named_command(
            &statement.name,
            "CREATE MATERIALIZED PROJECTION requires a name",
            LogicalCommand::CreateMaterializedProjection(statement.clone()),
        ),
        ProjectionStatementRef::RefreshMaterializedProjection(statement) => plan_named_command(
            &statement.name,
            "REFRESH MATERIALIZED PROJECTION requires a name",
            LogicalCommand::RefreshMaterializedProjection(statement.clone()),
        ),
        ProjectionStatementRef::DropMaterializedProjection(statement) => plan_named_command(
            &statement.name,
            "DROP MATERIALIZED PROJECTION requires a name",
            LogicalCommand::DropMaterializedProjection(statement.clone()),
        ),
        ProjectionStatementRef::CreateMaterializedView(statement) => plan_named_command(
            &statement.name,
            "CREATE MATERIALIZED VIEW requires a name",
            LogicalCommand::CreateMaterializedView(statement.clone()),
        ),
        ProjectionStatementRef::RefreshMaterializedView(statement) => plan_named_command(
            &statement.name,
            "REFRESH MATERIALIZED VIEW requires a name",
            LogicalCommand::RefreshMaterializedView(statement.clone()),
        ),
        ProjectionStatementRef::DropMaterializedView(statement) => plan_named_command(
            &statement.name,
            "DROP MATERIALIZED VIEW requires a name",
            LogicalCommand::DropMaterializedView(statement.clone()),
        ),
        ProjectionStatementRef::RenameMaterializedView(statement) => plan_named_command(
            &statement.name,
            "ALTER MATERIALIZED VIEW requires a name",
            LogicalCommand::RenameMaterializedView(statement.clone()),
        ),
        ProjectionStatementRef::AlterMaterializedProjection(statement) => plan_named_command(
            &statement.name,
            "ALTER MATERIALIZED PROJECTION requires a name",
            LogicalCommand::AlterMaterializedProjection(statement.clone()),
        ),
        ProjectionStatementRef::DropMaterializedProjectionVersion(statement) => plan_named_command(
            &statement.name,
            "DROP MATERIALIZED PROJECTION VERSION requires a name",
            LogicalCommand::DropMaterializedProjectionVersion(statement.clone()),
        ),
        ProjectionStatementRef::VerifyProjection(statement) => plan_named_command(
            &statement.name,
            "VERIFY PROJECTION requires a name",
            LogicalCommand::VerifyProjection(statement.clone()),
        ),
        ProjectionStatementRef::DiffProjection(statement) => plan_named_command(
            &statement.left.name,
            "DIFF PROJECTION requires a name",
            LogicalCommand::DiffProjection(statement.clone()),
        ),
        ProjectionStatementRef::CompareProjection(statement) => plan_named_command(
            &statement.target.name,
            "COMPARE PROJECTION requires a name",
            LogicalCommand::CompareProjection(statement.clone()),
        ),
        ProjectionStatementRef::PlanRepairProjection(statement) => plan_named_command(
            &statement.target.name,
            "PLAN REPAIR PROJECTION requires a name",
            LogicalCommand::PlanRepairProjection(statement.clone()),
        ),
        ProjectionStatementRef::RepairProjection(statement) => plan_named_command(
            &statement.target.name,
            "REPAIR PROJECTION requires a name",
            LogicalCommand::RepairProjection(statement.clone()),
        ),
    }
}

fn plan_retention_statement<A: Clone>(
    statement: RetentionStatementRef<'_>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    match statement {
        RetentionStatementRef::CreateRetentionPolicy(statement) => plan_named_command(
            &statement.name,
            "CREATE RETENTION POLICY requires a name",
            LogicalCommand::CreateRetentionPolicy(statement.clone()),
        ),
        RetentionStatementRef::AlterRetentionPolicy(statement) => plan_named_command(
            &statement.name,
            "ALTER RETENTION POLICY requires a name",
            LogicalCommand::AlterRetentionPolicy(statement.clone()),
        ),
        RetentionStatementRef::DropRetentionPolicy(statement) => plan_named_command(
            &statement.name,
            "DROP RETENTION POLICY requires a name",
            LogicalCommand::DropRetentionPolicy(statement.clone()),
        ),
        RetentionStatementRef::EnforceRetentionPolicy(statement) => plan_named_command(
            &statement.name,
            "ENFORCE RETENTION POLICY requires a name",
            LogicalCommand::EnforceRetentionPolicy(statement.clone()),
        ),
    }
}

fn plan_select<A: Clone>(select: &SelectStatement<A>) -> Result<LogicalPlan<A>, LogicalPlanError> {
    validate_logical_plan(select)?;
    let plan = LogicalPlan {
        command: None,
        source: select.source.clone(),
        collection: source_name(&select.source),
        ctes: select.ctes.clone(),
        distinct: select.distinct,
        distinct_on: select.distinct_on.clone(),
        projection: select.projection.clone(),
        filter: select.filter.clone(),
        group_by: select.group_by.clone(),
        grouping_subtotal: select.grouping_subtotal,
        having: select.having.clone(),
        order: select.order.clone(),
        limit: select.limit.clone(),
        offset: select.offset.clone(),
        set: select.set.clone(),
    };
    Ok(plan)
}

fn single_row_command_plan<A: Clone>(command: LogicalCommand<A>) -> LogicalPlan<A> {
    command_plan(command, QuerySource::SingleRow, String::new(), None)
}

fn plan_table_command<A: Clone>(
    table: &str,
    missing_message: &'static str,
    command: LogicalCommand<A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(table, missing_message)?;
    let collection = IdentifierPath::parse(table).map_err(LogicalPlanError::Planner)?;
    Ok(command_plan(
        command,
        QuerySource::Collection(collection),
        table.to_string(),
        Some(0),
    ))
}

fn plan_named_command<A: Clone>(
    name: &str,
    missing_message: &'static str,
    command: LogicalCommand<A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(name, missing_message)?;
    let collection = IdentifierPath::parse(name).map_err(LogicalPlanError::Planner)?;
    Ok(command_plan(
        command,
        QuerySource::Collection(collection),
        name.to_string(),
        Some(0),
    ))
}

/// Plans a command on a role. Its name is already read from the statement and
/// is no path: a quote or a dot in it belongs to the name.
fn plan_role_command<A: Clone>(
    role: &str,
    missing_message: &'static str,
    command: LogicalCommand<A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(role, missing_message)?;
    Ok(command_plan(
        command,
        QuerySource::Collection(IdentifierPath::from_field_name(role)),
        role.to_owned(),
        Some(0),
    ))
}

fn plan_create_table<A: Clone>(
    statement: &CreateTableStatement<A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(&statement.table, "CREATE TABLE requires a table name")?;
    plan_table_command(
        &statement.table,
        "CREATE TABLE requires a table name",
        LogicalCommand::CreateTable(statement.clone()),
    )
}

fn plan_alter_table<A: Clone>(
    statement: &AlterTableStatement<A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(&statement.table, "ALTER TABLE requires a table name")?;
    validate_alter_command(statement)?;
    if statement.if_exists {
        return Ok(single_row_command_plan(LogicalCommand::AlterTable(
            statement.clone(),
        )));
    }
    plan_table_command(
        &statement.table,
        "ALTER TABLE requires a table name",
        LogicalCommand::AlterTable(statement.clone()),
    )
}

fn plan_create_view<A: Clone>(
    statement: &CreateViewStatement,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(&statement.name, "CREATE VIEW requires a name")?;
    require_name(&statement.query, "CREATE VIEW requires a query body")?;
    plan_named_command(
        &statement.name,
        "CREATE VIEW requires a name",
        LogicalCommand::CreateView(statement.clone()),
    )
}

fn plan_create_index<A: Clone>(
    statement: &CreateIndexStatement<A>,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(&statement.table, "CREATE INDEX requires a collection name")?;
    require_name(&statement.name, "CREATE INDEX requires an index name")?;
    if (statement.fields.is_empty() && statement.expressions.is_empty())
        || statement.fields.iter().any(|field| field.trim().is_empty())
    {
        return Err(LogicalPlanError::Planner(
            "CREATE INDEX requires an indexed field".into(),
        ));
    }
    plan_table_command(
        &statement.table,
        "CREATE INDEX requires a collection name",
        LogicalCommand::CreateIndex(statement.clone()),
    )
}

fn plan_drop_index<A: Clone>(
    statement: &DropIndexStatement,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(&statement.name, "DROP INDEX requires an index name")?;
    if statement.table.trim().is_empty() {
        Ok(single_row_command_plan(LogicalCommand::DropIndex(
            statement.clone(),
        )))
    } else {
        plan_table_command(
            &statement.table,
            "DROP INDEX requires a collection name",
            LogicalCommand::DropIndex(statement.clone()),
        )
    }
}

fn plan_reindex<A: Clone>(
    statement: &ReindexStatement,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    let collection = match &statement.target {
        ReindexTarget::Index { collection, .. } => collection,
        ReindexTarget::Table { name } => name,
    };
    require_name(collection, "REINDEX requires an indexed table")?;
    plan_table_command(
        collection,
        "REINDEX requires an indexed table",
        LogicalCommand::Reindex(statement.clone()),
    )
}

fn plan_alter_index<A: Clone>(
    statement: &AlterIndexStatement,
) -> Result<LogicalPlan<A>, LogicalPlanError> {
    require_name(&statement.name, "ALTER INDEX requires an index name")?;
    if statement.collection.trim().is_empty() {
        return Ok(single_row_command_plan(LogicalCommand::AlterIndex(
            statement.clone(),
        )));
    }
    plan_table_command(
        &statement.collection,
        "ALTER INDEX requires an indexed table",
        LogicalCommand::AlterIndex(statement.clone()),
    )
}

fn command_plan<A: Clone>(
    command: LogicalCommand<A>,
    source: QuerySource<A>,
    collection: String,
    offset: Option<i64>,
) -> LogicalPlan<A> {
    LogicalPlan {
        command: Some(command),
        source,
        collection,
        ctes: Vec::new(),
        distinct: false,
        distinct_on: Vec::new(),
        projection: Vec::new(),
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: offset.map(Expr::IntegerLiteral),
        set: None,
    }
}

fn require_name(value: &str, message: &'static str) -> Result<(), LogicalPlanError> {
    if value.trim().is_empty() {
        return Err(LogicalPlanError::Planner(message.into()));
    }
    Ok(())
}

/// Return a finite nonnegative bound without evaluating attached parameters.
#[must_use]
pub fn constant_bound<A>(bound: Option<&Expr<A>>) -> Option<i64> {
    match bound? {
        Expr::IntegerLiteral(value) if *value >= 0 => Some(*value),
        _ => None,
    }
}

/// Whether an expression is admitted by the planner's integer LIMIT/OFFSET contract.
#[must_use]
pub fn is_admitted<A>(expr: &Expr<A>) -> bool {
    is_admitted_at_depth(expr, 0)
}

fn is_admitted_at_depth<A>(expr: &Expr<A>, depth: usize) -> bool {
    if depth > 128 {
        return false;
    }
    match expr {
        // The quoted text is read as an integer when the bound is evaluated.
        Expr::IntegerLiteral(_) | Expr::StringLiteral(_) | Expr::Null | Expr::Param(_) => true,
        Expr::Subquery(subquery) => matches!(subquery.kind, SubqueryKind::Scalar),
        Expr::UnaryNumeric { expr, .. } | Expr::IntegerNegate { expr, .. } => {
            is_admitted_at_depth(expr, depth + 1)
        }
        Expr::Cast {
            expr, data_type, ..
        } => is_integer(data_type) && is_admitted_at_depth(expr, depth + 1),
        Expr::Binary { left, op, right } => {
            matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul)
                && is_admitted_at_depth(left, depth + 1)
                && is_admitted_at_depth(right, depth + 1)
        }
        _ => false,
    }
}

fn is_integer(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt
    )
}

/// Returns the display name of a query source used for plan diagnostics.
#[must_use]
pub fn source_name<A>(source: &QuerySource<A>) -> String {
    match source {
        QuerySource::Values { .. } => "values".into(),

        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_name(source)
        }
        QuerySource::Collection(name) => name.to_string(),
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => name.clone(),
        QuerySource::SingleRow => "single_row".to_string(),
        QuerySource::Subquery { alias, .. } => alias.clone(),
        QuerySource::Join { .. } => "join".to_string(),
    }
}

fn validate_alter_command<A: Clone>(
    statement: &AlterTableStatement<A>,
) -> Result<(), LogicalPlanError> {
    if statement.table.trim().is_empty() {
        return Err(LogicalPlanError::Planner(
            "ALTER TABLE requires a table name".into(),
        ));
    }
    match &statement.operation {
        AlterTableOperation::Multiple { operations } => {
            validate_alter_actions(statement, operations)?;
        }
        AlterTableOperation::AddColumn { field, .. } => {
            if field.trim().is_empty() {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE ADD COLUMN requires a field".into(),
                ));
            }
        }
        AlterTableOperation::AddConstraint { .. }
        | AlterTableOperation::AddUniqueConstraintUsingIndex { .. }
        | AlterTableOperation::DropConstraint { .. }
        | AlterTableOperation::ValidateConstraint { .. }
        | AlterTableOperation::RenameConstraint { .. } => {
            validate_alter_constraint_command(&statement.operation)?;
        }
        AlterTableOperation::DropColumn { field, .. } => {
            if field.trim().is_empty() {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE DROP COLUMN requires a field".into(),
                ));
            }
            // Only the internal identity is undroppable. A declared `id`
            // column is an ordinary column (see
            // `planner::logical::reserved_id`) and drops like any other;
            // the binder reports it as unknown when undeclared.
            if is_row_identity_column(field.trim()) {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE cannot drop reserved field '_id'".into(),
                ));
            }
        }
        AlterTableOperation::RenameColumn { from, to } => {
            if from.trim().is_empty() {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE RENAME COLUMN requires a field".into(),
                ));
            }
            if to.trim().is_empty() {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE RENAME COLUMN requires a target field".into(),
                ));
            }
        }
        AlterTableOperation::RenameTo { table } => {
            if table.trim().is_empty() {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE RENAME TO requires a table name".into(),
                ));
            }
        }
        AlterTableOperation::ConfirmOwner { role, .. } => {
            if role.is_empty() {
                return Err(LogicalPlanError::Planner(
                    "OWNER TO requires a role name".into(),
                ));
            }
        }
        AlterTableOperation::SetSchema { schema } => {
            validate_alter_set_schema(schema)?;
        }
        AlterTableOperation::IgnoredStorageParameters { .. } => {}
        AlterTableOperation::SetAccessMethod { access_method } => {
            if !matches!(access_method.as_str(), "heap" | "columnar") {
                return Err(LogicalPlanError::Unsupported(format!(
                    "unsupported ALTER TABLE access method '{access_method}'"
                )));
            }
        }
        AlterTableOperation::AlterColumnSetDefault { field, .. }
        | AlterTableOperation::AlterColumnDropDefault { field }
        | AlterTableOperation::AlterColumnSetNotNull { field }
        | AlterTableOperation::AlterColumnStorage { field, .. }
        | AlterTableOperation::AlterColumnDropNotNull { field }
        | AlterTableOperation::AlterColumnIdentity { field, .. }
        | AlterTableOperation::AlterColumnType { field, .. } => {
            if field.trim().is_empty() {
                return Err(LogicalPlanError::Planner(
                    "ALTER TABLE ALTER COLUMN requires a field".into(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_alter_actions<A: Clone>(
    statement: &AlterTableStatement<A>,
    operations: &[AlterTableOperation<A>],
) -> Result<(), LogicalPlanError> {
    if operations.is_empty() {
        return Err(LogicalPlanError::Planner(
            "ALTER TABLE requires at least one action".into(),
        ));
    }
    for operation in operations {
        if matches!(operation, AlterTableOperation::ConfirmOwner { .. }) {
            return Err(LogicalPlanError::Unsupported(
                "OWNER TO must be a standalone operation".into(),
            ));
        }
        validate_alter_command(&AlterTableStatement {
            view: statement.view,
            table: statement.table.clone(),
            if_exists: statement.if_exists,
            operation: operation.clone(),
        })?;
    }
    Ok(())
}

fn validate_alter_constraint_command<A>(
    operation: &AlterTableOperation<A>,
) -> Result<(), LogicalPlanError> {
    match operation {
        AlterTableOperation::AddConstraint { constraints }
            if constraints.is_empty()
                || constraints
                    .iter()
                    .any(|constraint| constraint.field.trim().is_empty()) =>
        {
            Err(LogicalPlanError::Planner(
                "ALTER TABLE ADD CONSTRAINT requires a field".into(),
            ))
        }
        AlterTableOperation::AddUniqueConstraintUsingIndex {
            constraint_name,
            index_name,
        } if constraint_name
            .as_ref()
            .is_some_and(|name| name.trim().is_empty())
            || index_name.trim().is_empty() =>
        {
            Err(LogicalPlanError::Planner(
                "UNIQUE USING INDEX requires a valid index name".into(),
            ))
        }
        AlterTableOperation::DropConstraint { name, .. } if name.trim().is_empty() => {
            Err(LogicalPlanError::Planner(
                "ALTER TABLE DROP CONSTRAINT requires a constraint name".into(),
            ))
        }
        _ => Ok(()),
    }
}

fn validate_alter_set_schema(schema: &str) -> Result<(), LogicalPlanError> {
    if schema.trim().is_empty() {
        return Err(LogicalPlanError::Planner(
            "ALTER TABLE SET SCHEMA requires a schema name".into(),
        ));
    }
    Ok(())
}

fn validate_logical_plan<A>(select: &SelectStatement<A>) -> Result<(), LogicalPlanError> {
    for bound in select.limit.iter().chain(&select.offset) {
        if !is_admitted(bound) {
            return Err(LogicalPlanError::Planner(
                "unsupported pagination expression".into(),
            ));
        }
    }
    if source_name(&select.source).trim().is_empty() {
        return Err(LogicalPlanError::Planner(
            "planner cannot build plan for empty source name".to_string(),
        ));
    }

    if let Some(Expr::IntegerLiteral(limit)) = &select.limit {
        if *limit < 0 {
            return Err(LogicalPlanError::Planner(format!(
                "planner cannot build plan with negative limit: {limit}"
            )));
        }
    }

    if let Some(Expr::IntegerLiteral(offset)) = &select.offset {
        if *offset < 0 {
            return Err(LogicalPlanError::Planner(format!(
                "planner cannot build plan with negative offset: {offset}"
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests;
