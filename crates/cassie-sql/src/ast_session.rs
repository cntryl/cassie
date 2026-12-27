//! Session-scoped SQL objects: SQL-level prepared statements, cursors and
//! `DISCARD`.

use serde::{Deserialize, Serialize};

use super::ParsedStatement;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum SessionObjectStatement<A = ()> {
    Discard(DiscardTarget),
    Prepare(PrepareStatement<A>),
    Execute(ExecuteStatement),
    /// `DEALLOCATE [PREPARE] name`; `None` is `DEALLOCATE ALL`.
    Deallocate(Option<String>),
    DeclareCursor(DeclareCursorStatement<A>),
    Fetch(FetchStatement),
    /// `CLOSE name`; `None` is `CLOSE ALL`.
    CloseCursor(Option<String>),
    /// `UNLISTEN channel` or `UNLISTEN *`.
    Unlisten,
    LockTables(LockTablesStatement),
    Do(DoBlock),
    /// `SET SESSION AUTHORIZATION`; `None` is `DEFAULT`.
    SetSessionAuthorization(Option<String>),
    ResetSessionAuthorization,
    SetConstraints(SetConstraintsStatement),
}

/// `LOCK [TABLE] name [, ...] [IN mode MODE] [NOWAIT]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockTablesStatement {
    pub tables: Vec<super::IdentifierPath>,
    pub mode: TableLockMode,
    pub nowait: bool,
}

/// What a lock mode keeps out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableLockMode {
    /// `ACCESS SHARE`: nothing.
    AccessShare,
    /// `ROW SHARE` and `ROW EXCLUSIVE`: the exclusive modes.
    Write,
    /// Every stronger mode: writers and each other.
    Exclusive,
}

/// The body of `DO`, or a block in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoBlock {
    pub steps: Vec<DoStep>,
    pub handlers: Vec<DoHandler>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoStep {
    /// A statement, as written.
    Sql(String),
    /// `PERFORM query`: the text after the keyword.
    Perform(String),
    If {
        /// The condition of `IF` and of each `ELSIF`, with its statements.
        branches: Vec<(String, Vec<DoStep>)>,
        otherwise: Vec<DoStep>,
    },
    Block(DoBlock),
}

/// `WHEN condition [OR ...] THEN statements`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoHandler {
    pub conditions: Vec<DoCondition>,
    pub steps: Vec<DoStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoCondition {
    Others,
    State(String),
    /// The first two characters of the states of a class.
    Class(String),
}

/// `SET CONSTRAINTS {ALL | name, ...} {DEFERRED | IMMEDIATE}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetConstraintsStatement {
    /// `None` is `ALL`.
    pub names: Option<Vec<super::IdentifierPath>>,
    pub deferred: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscardTarget {
    All,
    Plans,
    Sequences,
    Temp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct PrepareStatement<A = ()> {
    pub name: String,
    /// Declared parameter types, as written.
    pub parameter_types: Vec<String>,
    /// The prepared statement's SQL text.
    pub statement_sql: String,
    pub statement: Box<ParsedStatement<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecuteStatement {
    pub name: String,
    /// Argument expressions, as written.
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = ""))]
pub struct DeclareCursorStatement<A = ()> {
    pub name: String,
    pub binary: bool,
    /// `SCROLL` is `Some(true)`, `NO SCROLL` is `Some(false)`.
    pub scroll: Option<bool>,
    pub hold: bool,
    pub query_sql: String,
    pub query: Box<ParsedStatement<A>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchStatement {
    pub cursor: String,
    pub direction: FetchDirection,
    /// `MOVE` positions the cursor without returning rows.
    pub move_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FetchDirection {
    /// `NEXT`, `count`, `FORWARD [count]`; `None` is `ALL`.
    Forward(Option<i64>),
    /// `PRIOR`, `BACKWARD [count]`; `None` is `ALL`.
    Backward(Option<i64>),
    /// `FIRST`, `LAST`, `ABSOLUTE count`.
    Absolute(i64),
    /// `RELATIVE count`.
    Relative(i64),
}

impl<A> SessionObjectStatement<A> {
    /// The statement's command tag, before any row count.
    #[must_use]
    pub const fn command_name(&self) -> &'static str {
        match self {
            Self::Discard(DiscardTarget::All) => "DISCARD ALL",
            Self::Discard(DiscardTarget::Plans) => "DISCARD PLANS",
            Self::Discard(DiscardTarget::Sequences) => "DISCARD SEQUENCES",
            Self::Discard(DiscardTarget::Temp) => "DISCARD TEMP",
            Self::Prepare(_) => "PREPARE",
            Self::Execute(_) => "EXECUTE",
            Self::Deallocate(Some(_)) => "DEALLOCATE",
            Self::Deallocate(None) => "DEALLOCATE ALL",
            Self::DeclareCursor(_) => "DECLARE CURSOR",
            Self::Fetch(FetchStatement {
                move_only: true, ..
            }) => "MOVE",
            Self::Fetch(_) => "FETCH",
            Self::CloseCursor(Some(_)) => "CLOSE CURSOR",
            Self::CloseCursor(None) => "CLOSE CURSOR ALL",
            Self::Unlisten => "UNLISTEN",
            Self::LockTables(_) => "LOCK TABLE",
            Self::Do(_) => "DO",
            Self::SetSessionAuthorization(_) => "SET",
            Self::ResetSessionAuthorization => "RESET",
            Self::SetConstraints(_) => "SET CONSTRAINTS",
        }
    }
}
