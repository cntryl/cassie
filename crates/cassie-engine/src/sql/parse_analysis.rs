//! Semantic analysis for wire Parse, without physical planning or constant folding.
//!
//! Keep catalog-sensitive calls intact for Describe and Execute. Irrevocable
//! UNKNOWN parameter type coercions are normalized with the declared Parse OIDs.
//! The temporary binding-analysis copy has its own query lease.
use super::literal_inputs::rejects_cast_with_controls;
use crate::sql::ast::{
    CreateTableStatement, Expr, ParsedStatement, QueryStatement, SessionObjectStatement,
};
use cassie_catalog::catalog::clone_footprint::Footprint;
pub(crate) use cassie_catalog::catalog::clone_footprint::{
    cte_clone_bytes, expression_clone_bytes, item_clone_bytes, select_clone_bytes,
    source_clone_bytes,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;

#[path = "parse_analysis/type_functions.rs"]
mod type_functions;
#[doc(hidden)]
pub use type_functions::normalize as normalize_type_functions;

/// The statement whose parameters a wire `Parse` of `statement` takes.
///
/// PostgreSQL analyzes the query of `DECLARE` and `CREATE TABLE AS`, also under
/// `EXPLAIN`, with the parameters of the whole statement, and gives the
/// arguments of `EXECUTE` none. Cassie explains no `DECLARE`.
#[doc(hidden)]
pub fn parameter_source(statement: &mut ParsedStatement) -> &mut ParsedStatement {
    if !holds_parameter_source(&statement.statement) {
        return statement;
    }
    match statement.statement {
        QueryStatement::Explain(ref mut explain) => parameter_source(&mut explain.statement),
        QueryStatement::SessionObject(SessionObjectStatement::DeclareCursor(ref mut declare)) => {
            &mut declare.query
        }
        QueryStatement::CreateTable(CreateTableStatement {
            as_query: Some(ref mut as_query),
            ..
        }) => &mut as_query.query,
        _ => statement,
    }
}

/// Whether `statement` takes its parameters from a query that it holds.
fn holds_parameter_source(statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::Explain(explain) => {
            matches!(explain.statement.statement, QueryStatement::CreateTable(_))
        }
        QueryStatement::SessionObject(SessionObjectStatement::DeclareCursor(_)) => true,
        QueryStatement::CreateTable(CreateTableStatement {
            as_query: Some(as_query),
            ..
        }) => !matches!(as_query.query.statement, QueryStatement::SessionObject(_)),
        _ => false,
    }
}

pub(crate) fn validate(
    parsed: &ParsedStatement,
    parameter_types: &[i32],
    catalog: &crate::catalog::Catalog,
    context: &cassie_binder::BindingContext,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    validate_with_declared_types(parsed, parameter_types, &[], catalog, context, controls)
}

pub fn validate_with_declared_types(
    parsed: &ParsedStatement,
    parameter_types: &[i32],
    declared_oids: &[i32],
    catalog: &crate::catalog::Catalog,
    context: &cassie_binder::BindingContext,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    if !requires_parameter_analysis(parsed, parameter_types, controls)? {
        return Ok(());
    }
    let bytes = Footprint::new(controls).statement(parsed, 0)?;
    let _analysis_memory = controls.reserve_query_memory(bytes)?;
    controls.check_interruption()?;
    let mut parameter_types = parameter_types.to_vec();
    super::binder::normalize_parameter_type_oids_for_database(
        &mut parameter_types,
        catalog,
        &context.database,
    );
    let mut analysis = parsed.clone();
    super::binder::values::bind_input_types(&mut analysis, &parameter_types)?;
    super::binder::coerce_parameterized_boolean_case_results(&mut analysis, &parameter_types);
    let mut bound = super::binder::bind_initial_with_declared_types(
        analysis,
        catalog,
        context,
        Some(controls),
        declared_oids,
    )?;
    super::binder::bind_boolean_parameters(
        &mut bound.statement,
        catalog,
        context,
        &parameter_types,
    )?;
    controls.check_interruption()
}

/// Reports a table or column that a write names and that does not exist, which
/// PostgreSQL finds before it misses the type of a parameter.
///
/// # Errors
/// Returns the error for the missing table or column.
#[doc(hidden)]
pub fn require_written_objects(
    parsed: &ParsedStatement,
    parameter_types: &[i32],
    catalog: &crate::catalog::Catalog,
    context: &cassie_binder::BindingContext,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    let is_write = matches!(
        parsed.statement,
        QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_)
    );
    if !is_write || !parameter_types.iter().any(|oid| matches!(oid, 0 | 705)) {
        return Ok(());
    }
    let bytes = Footprint::new(controls).statement(parsed, 0)?;
    let _analysis_memory = controls.reserve_query_memory(bytes)?;
    let bound = super::binder::bind_initial_with_declared_types(
        parsed.clone(),
        catalog,
        context,
        Some(controls),
        parameter_types,
    );
    match bound {
        Err(error) if matches!(error.sql_state(), "42P01" | "42703") => Err(error),
        _ => Ok(()),
    }
}

/// Bounds the live prepared AST independently of transient binding and raw protocol text.
///
/// # Errors
/// Returns a resource limit or interruption if the AST cannot be measured within its limits.
#[doc(hidden)]
pub fn retained_prepared_bytes(
    parsed: &ParsedStatement,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    let footprint = Footprint::new(controls);
    if is_select(parsed, controls)? {
        // Parser-built directories can retain their last geometric growth.
        return mul(footprint.statement(parsed, 0)?, 2);
    }
    // Non-SELECT statements have different ASTs. Their structured serialization
    // describes all fields and child nodes; count it without allocating a buffer.
    let encoded =
        cassie_core::request::accounted::retained::serialized_json_bytes(&parsed.statement)?;
    add(
        add(size_of::<ParsedStatement>(), parsed.raw_sql.capacity())?,
        mul(encoded, size_of::<Expr>().div_ceil(8))?,
    )
}

fn is_select(
    parsed: &ParsedStatement,
    controls: &QueryExecutionControls,
) -> Result<bool, CassieError> {
    let mut current = parsed;
    let mut depth = 0;
    loop {
        Footprint::new(controls).check(depth)?;
        depth += 1;
        match &current.statement {
            QueryStatement::Select(_) => return Ok(true),
            QueryStatement::Explain(explain) => current = &explain.statement,
            _ => return Ok(false),
        }
    }
}

fn requires_parameter_analysis(
    parsed: &ParsedStatement,
    parameter_types: &[i32],
    controls: &QueryExecutionControls,
) -> Result<bool, CassieError> {
    let mut current = parsed;
    let mut depth = 0;
    loop {
        Footprint::new(controls).check(depth)?;
        depth += 1;
        match &current.statement {
            QueryStatement::Explain(explain) => current = &explain.statement,
            QueryStatement::Select(_) => return Ok(true),
            QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_) => return Ok(!parameter_types.is_empty()),
            _ => return Ok(false),
        }
    }
}

/// Analyze required nested binding at its ordered position before any rows are read.
/// The temporary tree retires inside `validate` before its lease is released.
pub(super) fn validate_nested_copy(
    parsed: &ParsedStatement,
    controls: Option<&QueryExecutionControls>,
    needs_scope_validation: impl FnOnce() -> bool,
    validate: impl FnOnce(ParsedStatement) -> Result<(), CassieError>,
) -> Result<(), CassieError> {
    let footprint = Footprint::optional(controls, Some(rejects_cast_with_controls));
    let bytes = footprint.statement(parsed, 0)?;
    if !needs_scope_validation() && !footprint.rejected_cast.get() {
        return Ok(());
    }
    let _analysis_memory = controls
        .map(|controls| controls.reserve_query_memory(bytes))
        .transpose()?;
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    validate(parsed.clone())
}
