//! `DROP FUNCTION` and `DROP PROCEDURE`. Every routine of the list is checked
//! before the first one is deleted.

use super::{command_output, view_dependents, Cassie, QueryError};
use crate::sql::ast::{DropFunctionStatement, DropProcedureStatement, RoutineSignature};
use crate::sql::binder::missing_routine;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

pub(super) fn drop_functions(
    cassie: &Cassie,
    statement: &DropFunctionStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let functions = found(
        &statement.routines,
        statement.if_exists,
        "function",
        |routine| {
            cassie
                .catalog
                .get_function(&routine.name)
                .filter(|function| routine.fits(&function.args))
        },
    )?;
    if functions.is_empty() {
        return command_output::empty("DROP FUNCTION", controls);
    }
    if statement.cascade {
        return Err(QueryError::Cassie(
            cassie_runtime::DiagnosticError::new("0A000", "DROP FUNCTION CASCADE is not supported")
                .into(),
        ));
    }
    for (_, function) in &functions {
        view_dependents::reject_function_view_dependents(cassie, function)?;
    }

    let output = command_output::empty("DROP FUNCTION", controls)?;
    for (name, _) in &functions {
        cassie
            .midge
            .delete_function(name)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_function(name);
    }
    Ok(output)
}

pub(super) fn drop_procedures(
    cassie: &Cassie,
    statement: &DropProcedureStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let procedures = found(
        &statement.routines,
        statement.if_exists,
        "procedure",
        |routine| {
            cassie
                .catalog
                .get_procedure(&routine.name)
                .filter(|procedure| routine.fits(&procedure.args))
        },
    )?;

    let output = command_output::empty("DROP PROCEDURE", controls)?;
    for (name, _) in &procedures {
        cassie
            .midge
            .delete_procedure(name)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_procedure(name);
    }
    Ok(output)
}

/// The listed routines that exist, each once. A missing one is an error unless
/// the statement says `IF EXISTS`.
fn found<'a, T>(
    routines: &'a [RoutineSignature],
    if_exists: bool,
    noun: &str,
    lookup: impl Fn(&RoutineSignature) -> Option<T>,
) -> Result<Vec<(&'a str, T)>, QueryError> {
    let mut listed: Vec<(&'a str, T)> = Vec::new();
    for routine in routines {
        match lookup(routine) {
            Some(metadata) => {
                if !listed.iter().any(|(name, _)| *name == routine.name) {
                    listed.push((routine.name.as_str(), metadata));
                }
            }
            None if if_exists => {}
            None => return Err(QueryError::Cassie(missing_routine(noun, routine))),
        }
    }
    Ok(listed)
}
