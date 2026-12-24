//! SQL `PREPARE`, `EXECUTE` and `DEALLOCATE` over the session's shared
//! prepared-statement namespace.

use std::{mem::size_of, sync::Arc};

use super::{command_result, SessionObjectCall};
use crate::app::{Cassie, CassieSession, SessionPrepared, MAX_PREPARED_PER_SESSION};
use crate::sql::ast::{ExecuteStatement, PrepareStatement};
use crate::types::DataType;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::SessionObjectError;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

impl Cassie {
    pub(super) fn execute_prepare(
        &self,
        session: &CassieSession,
        prepare: &PrepareStatement,
        raw_sql: &str,
        call: SessionObjectCall<'_>,
    ) -> Result<QueryResult, CassieError> {
        let (exists, count) = session.with_owned_session_objects(|objects, _, _| {
            Ok((
                objects.prepared(&prepare.name).is_some(),
                objects.prepared_count(),
            ))
        })?;
        if exists {
            return Err(SessionObjectError::duplicate_prepared(&prepare.name).into());
        }
        if count >= MAX_PREPARED_PER_SESSION {
            return Err(CassieError::ResourceLimit(
                "prepared statement limit exceeded".to_string(),
            ));
        }
        // The description names the columns and types of the tables that the
        // statement reads, so it takes the privileges that `Parse` takes.
        self.authorize_role_object_access(session, &prepare.statement.statement)?;
        let parameter_count =
            prepare
                .parameter_types
                .len()
                .max(crate::sql::parser::max_positional_parameter(
                    &prepare.statement_sql,
                ));
        let mut bytes = SessionPrepared::registry_bytes(&prepare.name)?;
        bytes = add(bytes, add(raw_sql.len(), prepare.statement_sql.len())?)?;
        bytes = add(bytes, 4 * size_of::<usize>())?;
        bytes = add(bytes, mul(parameter_count, size_of::<String>())?)?;
        for data_type in &prepare.parameter_types {
            bytes = add(bytes, data_type.len())?;
        }
        let mut memory = call.controls.reserve_query_memory(bytes)?;
        let mut parameter_types = Vec::with_capacity(parameter_count);
        parameter_types.extend(prepare.parameter_types.iter().cloned());
        parameter_types.resize(parameter_count, String::new());
        let database = session.current_database().unwrap_or(&self.default_database);
        let parameter_oids = parameter_types
            .iter()
            .map(|name| parameter_oid(self, session, name, &self.catalog, database))
            .collect::<Result<Vec<_>, _>>()?;
        let parsed = (*prepare.statement).clone();
        let fingerprint = crate::runtime::sql_fingerprint(&parsed);
        let columns = if call.wire_output {
            self.describe_pgwire_parsed_statement_for_session(
                session,
                parsed,
                fingerprint,
                &parameter_oids,
            )?
        } else {
            self.describe_parsed_statement_for_session(
                session,
                parsed,
                fingerprint,
                &parameter_oids,
            )?
        };
        let result_bytes = columns
            .iter()
            .try_fold(mul(columns.len(), size_of::<String>())?, |bytes, column| {
                add(bytes, column.data_type.capacity())
            })?;
        memory.try_grow(result_bytes)?;
        let output = command_result("PREPARE", call.controls)?;
        let mut result_types = Vec::with_capacity(columns.len());
        result_types.extend(columns.into_iter().map(|column| column.data_type));
        let prepared = Arc::new(SessionPrepared {
            statement_text: Arc::from(raw_sql),
            body_sql: Arc::from(prepare.statement_sql.as_str()),
            parameter_types,
            result_types,
            wire_id: None,
            prepare_time: crate::types::extended::temporal::session::current_timestamp(),
            _registry_memory: memory,
            _wire_memory: None,
        });
        session.with_owned_session_objects(|objects, _, _| {
            if objects.prepared(&prepare.name).is_some() {
                return Err(SessionObjectError::duplicate_prepared(&prepare.name).into());
            }
            if objects.prepared_count() >= MAX_PREPARED_PER_SESSION {
                return Err(CassieError::ResourceLimit(
                    "prepared statement limit exceeded".to_owned(),
                ));
            }
            objects.insert_prepared(prepare.name.clone(), prepared);
            Ok(())
        })?;
        Ok(output)
    }

    pub(super) fn execute_prepared_sql(
        &self,
        session: &CassieSession,
        execute: &ExecuteStatement,
        call: SessionObjectCall<'_>,
    ) -> Result<QueryResult, CassieError> {
        let parsed = bound_statement(self, session, execute)?;
        let fingerprint = crate::runtime::sql_fingerprint(&parsed);
        self.execute_bound_statement_for_operation(
            session,
            parsed,
            fingerprint,
            (Vec::new(), &[], call.wire_output),
            call.mode,
            (call.controls, call.authority),
        )
    }

    /// The statement that `EXECUTE` runs, which the role may still read.
    pub(in crate::app) fn prepared_sql_query(
        &self,
        session: &CassieSession,
        execute: &ExecuteStatement,
    ) -> Result<crate::sql::ast::ParsedStatement, CassieError> {
        let parsed = bound_statement(self, session, execute)?;
        // A privilege may have been revoked since the statement was prepared.
        self.authorize_role_object_access(session, &parsed.statement)?;
        Ok(parsed)
    }

    pub(super) fn describe_prepared_sql(
        &self,
        session: &CassieSession,
        execute: &ExecuteStatement,
        wire_output: bool,
    ) -> Result<Vec<cassie_runtime::ColumnMeta>, CassieError> {
        let parsed = self.prepared_sql_query(session, execute)?;
        let fingerprint = crate::runtime::sql_fingerprint(&parsed);
        if wire_output {
            self.describe_pgwire_parsed_statement_for_session(session, parsed, fingerprint, &[])
        } else {
            self.describe_parsed_statement_for_session(session, parsed, fingerprint, &[])
        }
    }

    pub(super) fn execute_deallocate(
        session: &CassieSession,
        name: Option<&str>,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        let output = command_result(
            if name.is_some() {
                "DEALLOCATE"
            } else {
                "DEALLOCATE ALL"
            },
            controls,
        )?;
        session.with_owned_session_objects(|objects, _, _| {
            let Some(name) = name else {
                objects.clear_prepared();
                return Ok(());
            };
            objects
                .remove_prepared(name)
                .map(|_| ())
                .ok_or_else(|| CassieError::from(SessionObjectError::missing_prepared(name)))
        })?;
        Ok(output)
    }
}

/// The OID a declared parameter type binds as; an undeclared slot is
/// inferred from its use.
fn parameter_oid(
    cassie: &Cassie,
    session: &CassieSession,
    name: &str,
    catalog: &crate::catalog::Catalog,
    database: &str,
) -> Result<i32, CassieError> {
    if name.is_empty() {
        return Ok(0);
    }
    let data_type = cassie
        .parse_data_type_for_session(Some(session), name)
        .map_err(CassieError::Parse)?;
    if matches!(&data_type, DataType::Array(element) if matches!(element.as_ref(), DataType::Vector(_)))
    {
        return Err(CassieError::Unsupported(
            "VECTOR array parameter identities are not supported".to_string(),
        ));
    }
    let type_oid = if matches!(&data_type, DataType::Vector(_)) {
        crate::catalog::object_identity::type_oid_for_database(catalog, database, &data_type)
            .ok_or_else(|| {
                cassie_runtime::DiagnosticError::new("42704", "type \"vector\" does not exist")
            })?
    } else {
        data_type.type_oid()
    };
    i32::try_from(type_oid)
        .map_err(|_| CassieError::Parse(format!("type \"{name}\" has no wire identity")))
}

/// The prepared body with each `$n` replaced by its argument coerced to the
/// declared parameter type, as PostgreSQL evaluates `EXECUTE` arguments.
fn bound_statement(
    cassie: &Cassie,
    session: &CassieSession,
    execute: &ExecuteStatement,
) -> Result<crate::sql::ast::ParsedStatement, CassieError> {
    let prepared = session
        .with_session_objects(|objects| objects.prepared(&execute.name).cloned())
        .ok_or_else(|| SessionObjectError::missing_prepared(&execute.name))?;
    if execute.arguments.len() != prepared.parameter_types.len() {
        return Err(SessionObjectError::wrong_parameter_count(&execute.name).into());
    }
    let sql = crate::sql::parser::substitute_positional_parameters(&prepared.body_sql, |index| {
        let argument = execute.arguments.get(index.checked_sub(1)?)?;
        let declared = prepared.parameter_types.get(index - 1)?;
        Some(if declared.is_empty() {
            format!("({argument})")
        } else {
            format!("CAST(({argument}) AS {declared})")
        })
    });
    cassie.parse_statement_for_session(Some(session), &sql)
}

/// `pg_prepared_statements.parameter_types` text for one declared slot.
pub(crate) fn parameter_type_display(name: &str) -> String {
    if name.is_empty() {
        return "text".to_string();
    }
    let display = DataType::parse_sql(name).map_or_else(
        |_| name.to_ascii_lowercase(),
        |data_type| data_type.type_name(),
    );
    match display.as_str() {
        "int" => "integer".to_string(),
        "float" => "double precision".to_string(),
        _ => display,
    }
}
