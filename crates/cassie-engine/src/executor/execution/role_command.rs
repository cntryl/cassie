use super::command_output::empty as empty_command;
use super::{Cassie, CassieSession, QueryError};
use crate::sql::ast::{
    AlterRoleStatement, CreateRoleStatement, DatabaseConnectPrivilegeStatement, DropRoleStatement,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

pub(super) fn create_role(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &CreateRoleStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let database = session
        .and_then(CassieSession::current_database)
        .unwrap_or(cassie.default_database.as_str());
    let output = empty_command("CREATE ROLE", controls)?;
    if statement.aws_iam_login {
        cassie.create_aws_iam_role_in_database(&statement.name, statement.if_not_exists, database)
    } else {
        cassie.create_role_in_database(
            &statement.name,
            statement.login,
            statement.password.clone(),
            statement.if_not_exists,
            database,
        )
    }
    .map_err(QueryError::Cassie)?;

    Ok(output)
}

pub(super) fn alter_role(
    cassie: &Cassie,
    statement: &AlterRoleStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("ALTER ROLE", controls)?;
    if let Some(binding) = statement.aws_iam_binding.as_ref() {
        cassie.alter_aws_iam_role_binding(&statement.name, binding)
    } else {
        cassie.alter_role(&statement.name, statement.login, statement.password.clone())
    }
    .map_err(QueryError::Cassie)?;

    Ok(output)
}

pub(super) fn drop_role(
    cassie: &Cassie,
    statement: &DropRoleStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("DROP ROLE", controls)?;
    cassie
        .drop_role(&statement.name, statement.if_exists)
        .map_err(QueryError::Cassie)?;

    Ok(output)
}

pub(super) fn grant_database_connect(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DatabaseConnectPrivilegeStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let actor = session.ok_or(QueryError::Cassie(
        cassie_runtime::CassieError::Unauthorized,
    ))?;
    let output = empty_command("GRANT", controls)?;
    if let Some(object) = &statement.object {
        cassie
            .update_role_object_access(
                actor,
                &statement.role,
                &object.target,
                &object.privileges,
                true,
            )
            .map_err(QueryError::Cassie)?;
    } else {
        cassie
            .grant_role_database_access(actor, &statement.role, &statement.database)
            .map_err(QueryError::Cassie)?;
    }
    Ok(output)
}

pub(super) fn revoke_database_connect(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DatabaseConnectPrivilegeStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let actor = session.ok_or(QueryError::Cassie(
        cassie_runtime::CassieError::Unauthorized,
    ))?;
    let output = empty_command("REVOKE", controls)?;
    if let Some(object) = &statement.object {
        cassie
            .update_role_object_access(
                actor,
                &statement.role,
                &object.target,
                &object.privileges,
                false,
            )
            .map_err(QueryError::Cassie)?;
    } else {
        cassie
            .revoke_role_database_access(actor, &statement.role, &statement.database)
            .map_err(QueryError::Cassie)?;
    }
    Ok(output)
}
