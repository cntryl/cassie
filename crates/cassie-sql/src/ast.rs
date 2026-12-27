use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::declarations::FieldConstraint;
use cassie_core::catalog::declarations::IndexKind;
use cassie_core::types::DataType;

#[path = "ast_identifier.rs"]
mod ast_identifier;
pub use ast_identifier::{IdentifierComponent, IdentifierPath};

#[path = "ast_create_table.rs"]
mod ast_create_table;
pub use ast_create_table::{
    CreateTableAsClause, CreateTableLikeClause, CreateTableLikeFeature, CreateTableLikeOption,
};

#[path = "ast_schema.rs"]
mod ast_schema;
pub use ast_schema::{AlterTableOperation, AlterTableStatement, IdentityAlteration, OwnerTarget};
#[path = "ast_extension.rs"]
mod ast_extension;
pub use ast_extension::{ExtensionAction, ExtensionStatement};
#[path = "ast_domain.rs"]
mod ast_domain;
pub use ast_domain::{
    DomainAction, DomainAlteration, DomainCheckDefinition, DomainDefaultDefinition,
};
#[path = "ast_type.rs"]
mod ast_type;
pub use ast_type::{TypeAction, TypeAlteration, TypeAttribute, TypeStatement};
#[path = "ast_property_graph.rs"]
mod ast_property_graph;
pub use ast_property_graph::{
    CreatePropertyGraph, GraphEdgeMapping, GraphEndpoint, GraphLabel, GraphProperty,
    GraphVertexMapping, PropertyGraphAction, PropertyGraphStatement,
};
#[path = "ast_graph_table.rs"]
mod ast_graph_table;
pub use ast_graph_table::{
    GraphColumn, GraphEdgeDirection, GraphEdgePattern, GraphPathMode, GraphPathPattern,
    GraphPathStep, GraphQuantifier, GraphSelector, GraphSelectorKind, GraphTable,
    GraphTableBinding, GraphVariableBinding, GraphVariableKind, GraphVertexPattern,
    MAX_GRAPH_PATTERNS,
};
#[path = "ast_object_comment.rs"]
mod ast_object_comment;
pub use ast_object_comment::{CommentOnObjectKind, CommentOnStatement};

#[path = "ast_query.rs"]
mod ast_query;
#[path = "ast_routine_drop.rs"]
mod ast_routine_drop;
pub use ast_routine_drop::{DropFunctionStatement, DropProcedureStatement, RoutineSignature};
#[path = "ast_table_function.rs"]
mod ast_table_function;
pub use ast_table_function::{
    ExistsBehavior, JsonBehavior, JsonQuotes, JsonTableColumn, JsonTableExistsColumn,
    JsonTableNested, JsonTableRootError, JsonTableSpec, JsonTableValueColumn, JsonWrapper,
    RecordColumn, TableFunctionForm,
};
#[path = "ast_session.rs"]
mod ast_session;
pub use ast_session::{
    DeclareCursorStatement, DiscardTarget, DoBlock, DoCondition, DoHandler, DoStep,
    ExecuteStatement, FetchDirection, FetchStatement, LockTablesStatement, PrepareStatement,
    SessionObjectStatement, SetConstraintsStatement, TableLockMode,
};
#[path = "ast_truth.rs"]
mod ast_truth;
pub use ast_truth::TruthValue;
#[path = "ast_row.rs"]
mod ast_row;
pub use ast_row::{RowComparison, RowComparisonOp};
#[path = "ast_subquery.rs"]
mod ast_subquery;
pub use ast_subquery::{SubqueryExpr, SubqueryKind, SUBQUERY_MULTIPLE_ROWS};
#[path = "ast_dml.rs"]
mod ast_dml;
#[path = "ast_visit.rs"]
mod ast_visit;
pub use ast_dml::{
    AssignedCast, MergeAction, MergeClause, MergeMatch, MergeStatement, MutationSource,
    MutationSourceField, ReturningAliases, RowSubqueryAssignment, TruncateStatement,
    DEFAULT_ASSIGNMENT_MARKER, MERGE_ACTION_COLUMN,
};
pub use ast_query::{
    is_record_syntax_function, AggregateQuantifier, ArraySubscript, BinaryOp, Bm25Params,
    CastIdentity, CommonTableExpression, CteCycle, CteMaterialization, CteQuery, CteSearch,
    CteSearchOrder, Expr, FunctionCall, JoinKind, JoinNames, NullsOrder, OrderExpr, OrderPosition,
    QuerySource, RangeOffset, RangeOffsets, SelectItem, SelectSet, SelectStatement, SetOperator,
    SortDirection, TableSampleMethod, UnaryNumericOp, WindowFrame, WindowFrameBound,
    WindowFrameExclusion, WindowFrameUnit, WindowFunctionCall, ARRAY_CONSTRUCTOR_FUNCTION,
    FIELD_ACCESS_ALL, FIELD_ACCESS_FUNCTION, JSONB_ARRAY_ABSENT_ON_NULL, JSONB_ARRAY_NULL_ON_NULL,
    JSON_ARRAY_NULL_ON_NULL, NAMED_ROW_FUNCTION, NO_RETURNING_COLUMN, ROW_CONSTRUCTOR_FUNCTION,
    SELECT_SET_FUNCTIONS, UNNAMED_SUBQUERY_ALIAS, VARIADIC_ARRAY_ARGUMENT_FUNCTION,
};

/// Array subscripts attached to one UPDATE assignment target.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct UpdateTarget<A = ()> {
    /// Index in `UpdateStatement::assignments` for the base column assignment.
    pub assignment_index: usize,
    /// Array index and slice expressions, in PostgreSQL subscript order.
    pub subscripts: Vec<ArraySubscript<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct ParsedStatement<A = ()> {
    pub raw_sql: String,
    pub statement: QueryStatement<A>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionArg {
    pub name: String,
    pub data_type: DataType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Volatility {
    Immutable,
    Stable,
    Volatile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum QueryStatement<A = ()> {
    Explain(ExplainStatement<A>),
    Select(Box<SelectStatement<A>>),
    Show(ShowStatement),
    Set(SetStatement),
    Copy(CopyStatement),
    Insert(InsertStatement<A>),
    Update(UpdateStatement<A>),
    Delete(DeleteStatement<A>),
    Truncate(TruncateStatement),
    Merge(Box<MergeStatement<A>>),
    Transaction(TransactionStatement),
    SessionObject(SessionObjectStatement<A>),
    CreateTable(CreateTableStatement<A>),
    DropTable(DropTableStatement),
    AlterTable(AlterTableStatement<A>),
    CreateSequence(CreateSequenceStatement),
    AlterSequence(AlterSequenceStatement),
    DropSequence(DropSequenceStatement),
    CreateDatabase(CreateDatabaseStatement),
    DropDatabase(DropDatabaseStatement),
    CreateSchema(CreateSchemaStatement),
    CommentOn(CommentOnStatement),
    CreateView(CreateViewStatement),
    DropView(DropViewStatement),
    CreateRole(CreateRoleStatement),
    AlterRole(AlterRoleStatement),
    DropRole(DropRoleStatement),
    GrantDatabaseConnect(DatabaseConnectPrivilegeStatement),
    RevokeDatabaseConnect(DatabaseConnectPrivilegeStatement),
    CreateIndex(CreateIndexStatement<A>),
    DropIndex(DropIndexStatement),
    AlterIndex(AlterIndexStatement),
    Reindex(ReindexStatement),
    CreateRollup(CreateRollupStatement<A>),
    RefreshRollup(RefreshRollupStatement),
    DropRollup(DropRollupStatement),
    CreateMaterializedProjection(CreateMaterializedProjectionStatement),
    RefreshMaterializedProjection(RefreshMaterializedProjectionStatement),
    DropMaterializedProjection(DropMaterializedProjectionStatement),
    CreateMaterializedView(CreateMaterializedViewStatement),
    RefreshMaterializedView(RefreshMaterializedViewStatement),
    DropMaterializedView(DropMaterializedViewStatement),
    RenameMaterializedView(RenameMaterializedViewStatement),
    AlterMaterializedProjection(AlterMaterializedProjectionStatement),
    DropMaterializedProjectionVersion(DropMaterializedProjectionVersionStatement),
    VerifyProjection(VerifyProjectionStatement),
    DiffProjection(DiffProjectionStatement),
    CompareProjection(CompareProjectionStatement),
    PlanRepairProjection(PlanRepairProjectionStatement),
    RepairProjection(RepairProjectionStatement),
    CreateRetentionPolicy(CreateRetentionPolicyStatement),
    AlterRetentionPolicy(AlterRetentionPolicyStatement),
    DropRetentionPolicy(DropRetentionPolicyStatement),
    EnforceRetentionPolicy(EnforceRetentionPolicyStatement),
    CreateFunction(CreateFunctionStatement),
    DropFunction(DropFunctionStatement),
    CreateProcedure(CreateProcedureStatement),
    DropProcedure(DropProcedureStatement),
    CallProcedure(CallProcedureStatement<A>),
    Extension(ExtensionStatement),
    Type(TypeStatement),
    PropertyGraph(PropertyGraphStatement),
    DropSchema(DropSchemaStatement),
    AlterSchema(AlterSchemaStatement),
}

#[path = "statement_routing.rs"]
mod statement_routing;
pub use statement_routing::{
    CatalogStatement, CatalogStatementRef, ProjectionStatement, ProjectionStatementRef,
    RetentionStatement, RetentionStatementRef, RuntimeStatement, RuntimeStatementRef,
    StatementFamily, StatementRoute, StatementRouteRef,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CopyFormat {
    Csv,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyStatement {
    pub table: String,
    pub columns: Vec<String>,
    pub format: CopyFormat,
    pub header: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct ExplainStatement<A = ()> {
    pub analyze: bool,
    pub statement: Box<ParsedStatement<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionStatement {
    pub action: TransactionAction,
    pub isolation: Option<TransactionIsolation>,
    #[serde(default)]
    pub modes: TransactionModes,
    #[serde(default)]
    pub chain: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionModes {
    pub read_only: Option<bool>,
    pub deferrable: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransactionAction {
    Begin,
    Commit,
    Rollback,
    Savepoint { name: String },
    RollbackTo { name: String },
    Release { name: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransactionIsolation {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum InsertSource<A = ()> {
    Values(Vec<Vec<Expr<A>>>),
    Select(Box<SelectStatement<A>>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct InsertConflictClause<A = ()> {
    pub target_fields: Vec<String>,
    pub action: InsertConflictAction<A>,
    /// `ON CONFLICT ON CONSTRAINT name`.
    #[serde(default)]
    pub constraint: Option<String>,
    /// Expression inference elements such as `(lower(email))`.
    #[serde(default)]
    pub target_expressions: Vec<Expr<A>>,
    /// The `WHERE` predicate that infers a partial unique index.
    #[serde(default)]
    pub target_predicate: Option<Expr<A>>,
    /// `DO UPDATE SET (a, b) = (SELECT ...)` assignments.
    #[serde(default)]
    pub update_row_subqueries: Vec<RowSubqueryAssignment<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum InsertConflictAction<A = ()> {
    DoNothing,
    DoUpdate {
        assignments: Vec<(String, Expr<A>)>,
        filter: Option<Expr<A>>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct InsertStatement<A = ()> {
    pub table: IdentifierPath,
    pub columns: Vec<String>,
    /// One `column[subscript]` target for the corresponding VALUES position.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub array_targets: Vec<UpdateTarget<A>>,
    pub source: InsertSource<A>,
    pub on_conflict: Option<InsertConflictClause<A>>,
    pub returning: Vec<SelectItem<A>>,
    /// `OVERRIDING { SYSTEM | USER } VALUE`.
    #[serde(default)]
    pub overriding: Option<InsertOverriding>,
    /// `INSERT INTO table AS alias`.
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub returning_aliases: Option<ReturningAliases>,
    /// `WITH` queries attached to the statement. Each nested query also
    /// carries them; a data-modifying one runs once, from this list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ctes: Vec<CommonTableExpression<A>>,
    /// The conversions of what the query of `source` gives, added by the binder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub casts: Vec<AssignedCast>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InsertOverriding {
    /// Explicit values replace `GENERATED ALWAYS` identity values.
    System,
    /// Explicit identity values are discarded in favour of generated ones.
    User,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct UpdateStatement<A = ()> {
    pub table: IdentifierPath,
    pub assignments: Vec<(String, Expr<A>)>,
    /// Subscript metadata for assignments such as `items[2] = value`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub array_targets: Vec<UpdateTarget<A>>,
    pub filter: Option<Expr<A>>,
    pub returning: Vec<SelectItem<A>>,
    #[serde(default)]
    pub alias: Option<String>,
    /// `UPDATE ... FROM source`.
    #[serde(default)]
    pub from: Option<MutationSource<A>>,
    #[serde(default)]
    pub row_subqueries: Vec<RowSubqueryAssignment<A>>,
    #[serde(default)]
    pub returning_aliases: Option<ReturningAliases>,
    /// `WITH` queries attached to the statement. Each nested query also
    /// carries them; a data-modifying one runs once, from this list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ctes: Vec<CommonTableExpression<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct DeleteStatement<A = ()> {
    pub table: IdentifierPath,
    pub filter: Option<Expr<A>>,
    pub returning: Vec<SelectItem<A>>,
    #[serde(default)]
    pub alias: Option<String>,
    /// `DELETE ... USING source`.
    #[serde(default)]
    pub using: Option<MutationSource<A>>,
    #[serde(default)]
    pub returning_aliases: Option<ReturningAliases>,
    /// `WITH` queries attached to the statement. Each nested query also
    /// carries them; a data-modifying one runs once, from this list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ctes: Vec<CommonTableExpression<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct CreateTableStatement<A = ()> {
    pub table: IdentifierPath,
    pub fields: Vec<FieldDefinition<A>>,
    pub if_not_exists: bool,
    pub storage_mode: cassie_core::catalog::declarations::CollectionStorageMode,
    /// Storage parameters of PostgreSQL that have no effect here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored_parameters: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_query: Option<CreateTableAsClause<A>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<CreateTableLikeClause>,
    /// Present for a temporary table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporary: Option<TemporaryTableEnd>,
}

/// `ON COMMIT`: what the end of a transaction does to a temporary table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemporaryTableEnd {
    Preserve,
    DeleteRows,
    Drop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct CreateIndexStatement<A = ()> {
    pub name: String,
    pub table: IdentifierPath,
    pub fields: Vec<String>,
    pub expressions: Vec<Expr<A>>,
    pub include_fields: Vec<String>,
    pub predicate: Option<Expr<A>>,
    pub if_not_exists: bool,
    pub unique: bool,
    pub kind: IndexKind,
    pub options: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct CreateRollupStatement<A = ()> {
    pub name: String,
    pub source: String,
    pub bucket: FunctionCall<A>,
    pub group_by: Vec<Expr<A>>,
    pub aggregates: Vec<SelectItem<A>>,
    pub filter: Option<Expr<A>>,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshRollupStatement {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropRollupStatement {
    pub name: String,
    pub if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMaterializedProjectionStatement {
    pub name: String,
    pub if_not_exists: bool,
    pub options: BTreeMap<String, String>,
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshMaterializedProjectionStatement {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropMaterializedProjectionStatement {
    pub name: String,
    pub if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMaterializedViewStatement {
    pub name: String,
    pub if_not_exists: bool,
    pub columns: Vec<String>,
    pub query: String,
    pub with_data: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshMaterializedViewStatement {
    pub name: String,
    pub with_data: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropMaterializedViewStatement {
    pub name: String,
    pub if_exists: bool,
}

/// Rename one SQL materialized view within its existing schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameMaterializedViewStatement {
    pub name: String,
    /// `None` is `SET ACCESS METHOD heap`, which leaves the view unchanged.
    pub new_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterMaterializedProjectionStatement {
    pub name: String,
    pub operation: AlterMaterializedProjectionOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlterMaterializedProjectionOperation {
    BuildVersion,
    ActivateVersion {
        version_id: String,
        unsafe_override: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropMaterializedProjectionVersionStatement {
    pub name: String,
    pub version_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyProjectionStatement {
    pub name: String,
    pub version_id: Option<String>,
    pub mode: ProjectionVerificationMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectionDiffTarget {
    pub name: String,
    pub version_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffProjectionStatement {
    pub left: ProjectionDiffTarget,
    pub right: ProjectionDiffTarget,
    pub limit: Option<usize>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareProjectionStatement {
    pub target: ProjectionDiffTarget,
    pub manifest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanRepairProjectionStatement {
    pub target: ProjectionDiffTarget,
    pub scope: ProjectionRepairScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairProjectionStatement {
    pub target: ProjectionDiffTarget,
    pub scope: ProjectionRepairScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectionRepairScope {
    Row,
    Range,
    Index,
    ProjectionVersion,
    FullRebuild,
}

impl ProjectionRepairScope {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Range => "range",
            Self::Index => "index",
            Self::ProjectionVersion => "projection_version",
            Self::FullRebuild => "full_rebuild",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectionVerificationMode {
    MetadataOnly,
    HashesOnly,
    IndexesOnly,
    Full,
}

impl ProjectionVerificationMode {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MetadataOnly => "metadata_only",
            Self::HashesOnly => "hashes_only",
            Self::IndexesOnly => "indexes_only",
            Self::Full => "full",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRetentionPolicyStatement {
    pub name: String,
    pub collection: String,
    pub timestamp_field: String,
    pub retention_duration: String,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterRetentionPolicyStatement {
    pub name: String,
    pub action: AlterRetentionPolicyAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlterRetentionPolicyAction {
    SetDuration(String),
    ScheduleDaily { start_at: String },
    Suspend,
    Resume,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropRetentionPolicyStatement {
    pub name: String,
    pub if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnforceRetentionPolicyStatement {
    pub name: String,
    pub at: String,
    pub mode: RetentionEnforcementMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetentionEnforcementMode {
    At,
    DueAt,
}

impl RetentionEnforcementMode {
    #[must_use]
    pub fn keyword(self) -> &'static str {
        match self {
            Self::At => "AT",
            Self::DueAt => "DUE AT",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateFunctionStatement {
    pub name: String,
    pub if_not_exists: bool,
    /// `CREATE OR REPLACE`: an existing function of this name is redefined.
    #[serde(default)]
    pub or_replace: bool,
    pub args: Vec<FunctionArg>,
    pub return_type: DataType,
    pub volatility: Volatility,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProcedureStatement {
    pub name: String,
    pub if_not_exists: bool,
    /// `CREATE OR REPLACE`: an existing procedure of this name is redefined.
    #[serde(default)]
    pub or_replace: bool,
    pub args: Vec<FunctionArg>,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct CallProcedureStatement<A = ()> {
    pub name: String,
    pub args: Vec<Expr<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShowStatement {
    pub variable: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetStatement {
    pub variable: String,
    pub value: Option<String>,
    #[serde(default)]
    pub action: SettingAction,
    /// `SET LOCAL`: the value lasts until the end of the transaction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingAction {
    #[default]
    Set,
    SetDefault,
    Reset,
    ResetAll,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropIndexStatement {
    pub name: String,
    /// Empty when the SQL omits the optional `ON` relation qualifier.
    pub table: String,
    /// Further indexes of the same statement.
    #[serde(default)]
    pub additional: Vec<DropIndexTarget>,
    pub if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropIndexTarget {
    pub name: String,
    pub table: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterIndexStatement {
    pub name: String,
    pub collection: String,
    pub if_exists: bool,
    pub operation: AlterIndexOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlterIndexOperation {
    Rename { new_name: String },
    Set(BTreeMap<String, String>),
    Reset(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReindexStatement {
    pub target: ReindexTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ReindexTarget {
    Index { collection: String, name: String },
    Table { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropTableStatement {
    pub table: String,
    #[serde(default)]
    pub additional_tables: Vec<String>,
    pub if_exists: bool,
    pub cascade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSequenceStatement {
    pub name: String,
    pub if_not_exists: bool,
    /// The type used when `options` has no `AS` clause.
    pub data_type: DataType,
    #[serde(default)]
    pub options: cassie_core::catalog::declarations::SequenceOptions,
    #[serde(default)]
    pub owned_by: Option<SequenceOwnedBy>,
    #[serde(default)]
    pub persistence: cassie_core::catalog::declarations::SequencePersistence,
}

/// `OWNED BY table.column` or `OWNED BY NONE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceOwnedBy {
    None,
    Column { table: String, column: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterSequenceStatement {
    pub name: String,
    pub if_exists: bool,
    #[serde(default)]
    pub rename_to: Option<String>,
    pub options: cassie_core::catalog::declarations::SequenceOptions,
    pub owned_by: Option<SequenceOwnedBy>,
    pub persistence: Option<cassie_core::catalog::declarations::SequencePersistence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropSequenceStatement {
    pub name: String,
    pub if_exists: bool,
    #[serde(default)]
    pub cascade: bool,
    /// Further names in `DROP SEQUENCE a, b, ...`.
    #[serde(default)]
    pub additional_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSchemaStatement {
    pub schema: String,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateDatabaseStatement {
    pub name: String,
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropDatabaseStatement {
    pub name: String,
    pub if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropSchemaStatement {
    pub schema: String,
    pub if_exists: bool,
    pub cascade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterSchemaStatement {
    pub schema: String,
    pub operation: AlterSchemaOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlterSchemaOperation {
    RenameTo { schema: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateViewStatement {
    pub name: String,
    #[serde(default)]
    pub column_names: Vec<String>,
    pub if_not_exists: bool,
    #[serde(default)]
    pub or_replace: bool,
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropViewStatement {
    pub name: String,
    #[serde(default)]
    pub additional_names: Vec<String>,
    pub if_exists: bool,
    #[serde(default)]
    pub cascade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoleStatement {
    pub name: String,
    pub if_not_exists: bool,
    pub login: bool,
    #[serde(default)]
    pub aws_iam_login: bool,
    pub password: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterRoleStatement {
    pub name: String,
    pub login: Option<bool>,
    pub password: Option<String>,
    #[serde(default)]
    pub aws_iam_binding: Option<AlterAwsIamBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterAwsIamBinding {
    pub bind: bool,
    #[serde(default)]
    pub workload: bool,
    pub role_arn: String,
    pub issuer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropRoleStatement {
    pub name: String,
    pub if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseConnectPrivilegeStatement {
    pub database: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectPrivilegeStatement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectPrivilegeStatement {
    pub target: ObjectPrivilegeTarget,
    pub privileges: Vec<cassie_core::catalog::declarations::RoleObjectPrivilege>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum ObjectPrivilegeTarget {
    Schema(String),
    /// The tables that the statement names.
    Tables(Vec<String>),
    /// Every table that the named schemas hold when the statement runs.
    TablesInSchema(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct FieldDefinition<A = ()> {
    pub name: String,
    pub data_type: DataType,
    pub constraints: Vec<FieldConstraint<A>>,
}
