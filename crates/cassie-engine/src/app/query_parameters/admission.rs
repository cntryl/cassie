//! Shared checked SELECT semantics before execution, description and EXPLAIN shortcuts.

use crate::app::{Cassie, CassieSession};
use crate::catalog::FunctionInputScope;
use crate::sql::{
    checked_parameter_types_in_scope, AdmittedParameterTypes, ParameterAdmissionError,
    ParsedStatement, PrivateParameterTypeInput, QueryStatement,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

pub(in crate::app) struct BoundParameterTypes {
    effective: Vec<i32>,
    admitted: Option<AdmittedParameterTypes>,
}

impl BoundParameterTypes {
    pub(in crate::app) fn types(&self) -> &[i32] {
        self.admitted
            .as_ref()
            .map_or(self.effective.as_slice(), AdmittedParameterTypes::types)
    }

    pub(in crate::app) fn is_admitted(&self) -> bool {
        self.admitted.is_some()
    }
}

impl Cassie {
    pub(super) fn with_parameter_input_scope<R>(
        &self,
        session: &CassieSession,
        inspect: impl FnOnce(&FunctionInputScope<'_>) -> R,
    ) -> R {
        session.with_search_path(|search_path| {
            inspect(&FunctionInputScope {
                database: session.current_database().unwrap_or(&self.default_database),
                search_path,
                user: &session.user,
                enforce_database_scope: self.database_catalog_enforced(),
            })
        })
    }
}

pub(in crate::app) fn prepare_bound_parameters(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &mut ParsedStatement,
    params: &mut [crate::types::Value],
    declared_oids: &[i32],
    sql_fingerprint: u64,
    controls: &QueryExecutionControls,
) -> Result<(BoundParameterTypes, bool), CassieError> {
    let database = session
        .current_database()
        .unwrap_or(&cassie.default_database);
    let mut inference_oids = declared_oids.to_vec();
    crate::sql::binder::normalize_parameter_type_oids_for_database(
        &mut inference_oids,
        &cassie.catalog,
        database,
    );
    crate::app::enum_parameters::coerce_declared(&cassie.catalog, database, declared_oids, params)?;
    let mut effective = super::effective_parameter_type_oids(params, &inference_oids);
    let reuse = (params.is_empty() && declared_oids.is_empty())
        .then(|| admission_context(cassie, session, sql_fingerprint));
    let mut admitted = if reuse
        .as_ref()
        .is_some_and(|context| cassie.runtime.clean_admission_seen(context))
    {
        Some(AdmittedParameterTypes::reused_empty(controls).map_err(project_error)?)
    } else {
        let admitted = admit_parameter_types(
            cassie,
            Some(session),
            statement,
            PrivateParameterTypeInput::Embedded {
                effective: &effective,
                values: params,
            },
            controls,
        )?;
        if let (Some(context), Some(clean)) = (reuse, admitted.as_ref()) {
            if !clean.requires_binding() && clean.types().is_empty() {
                cassie.runtime.record_clean_admission(context);
            }
        }
        admitted
    };
    let contextual = super::canonicalize_string_parameters(statement, cassie, session, params);
    for (index, oid) in contextual {
        // A string without a declared type is read as what it is compared with.
        if matches!(inference_oids.get(index), None | Some(0 | 705)) {
            effective[index] = oid;
            if let Some(admitted) = &mut admitted {
                admitted.set_type(index, oid);
            }
        }
    }
    let bound =
        crate::sql::pagination::resolve_statement(statement, params, &inference_oids, controls)?;
    Ok((
        BoundParameterTypes {
            effective,
            admitted,
        },
        bound,
    ))
}

/// The inputs of a parameterless admission besides the statement, which
/// `sql_fingerprint` identifies as it does for the plan cache.
fn admission_context(
    cassie: &Cassie,
    session: &CassieSession,
    sql_fingerprint: u64,
) -> crate::runtime::statement_cache::AdmissionContext {
    // Read the revisions first: a concurrent catalog change then leaves this
    // admission under the older key, which no later lookup produces.
    let binding_revision = cassie.catalog.binding_revision();
    let schema_epoch = cassie.runtime.schema_epoch();
    crate::runtime::statement_cache::AdmissionContext {
        sql_fingerprint,
        user: session.user.clone(),
        database: session
            .current_database()
            .unwrap_or(&cassie.default_database)
            .to_owned(),
        search_path: session.with_search_path(<[String]>::to_vec),
        binding_revision,
        schema_epoch,
    }
}

#[cfg(test)]
#[path = "admission_reuse_tests.rs"]
mod reuse_tests;

pub(in crate::app) fn admit_parameter_types(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &ParsedStatement,
    input: PrivateParameterTypeInput<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<AdmittedParameterTypes>, CassieError> {
    let mut query = &statement.statement;
    while let QueryStatement::Explain(explain) = query {
        query = &explain.statement.statement;
    }
    if !matches!(
        query,
        QueryStatement::Select(_)
            | QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_)
    ) {
        // This slice preserves the existing embedded DML and command validation paths.
        return Ok(None);
    }
    let result = match session {
        Some(session) => cassie.with_parameter_input_scope(session, |scope| {
            checked_parameter_types_in_scope(
                statement,
                input,
                &cassie.catalog,
                controls,
                Some(scope),
            )
        }),
        None => checked_parameter_types_in_scope(statement, input, &cassie.catalog, controls, None),
    };
    let admitted = result.map_err(project_error)?;
    if admitted.requires_binding() {
        // A rejected literal must reach ordered binding before any cache lookup.
        crate::sql::parse_analysis::validate(
            statement,
            admitted.types(),
            &cassie.catalog,
            &cassie.binding_context_for_session(session),
            controls,
        )?;
        admitted.final_check().map_err(project_error)?;
    }
    Ok(Some(admitted))
}

fn project_error(error: ParameterAdmissionError) -> CassieError {
    match error {
        ParameterAdmissionError::Memory(message) => CassieError::ResourceLimit(message),
        ParameterAdmissionError::Canceled => CassieError::QueryCanceled,
        ParameterAdmissionError::Deadline => CassieError::DeadlineExceeded,
        ParameterAdmissionError::InvalidParam(message)
        | ParameterAdmissionError::LegacyConflict(message) => CassieError::Planner(message),
        ParameterAdmissionError::InvalidBooleanLiteral {
            input,
            _reservation: reservation,
        } => {
            let error =
                CassieError::Execution(format!("invalid input syntax for type boolean: {input:?}"));
            drop(input);
            drop(reservation);
            error
        }
        ParameterAdmissionError::InvalidScalarLiteral {
            input,
            diagnostic,
            _reservation: reservation,
        } => {
            let mut message = String::new();
            diagnostic
                .write(&input, &mut message)
                .expect("String formatting cannot fail");
            let error = CassieError::Execution(message);
            drop(input);
            drop(reservation);
            error
        }
        ParameterAdmissionError::ByteaInput(error) => error.into(),
        ParameterAdmissionError::FunctionDiagnostic {
            sqlstate,
            message,
            _reservation: reservation,
            ..
        } => {
            let error = match sqlstate {
                "0A000" => CassieError::Unsupported(message),
                "42725" => CassieError::AmbiguousFunction(message),
                _ => CassieError::Execution(message),
            };
            drop(reservation);
            error
        }
        ParameterAdmissionError::NonAggregateModifier {
            message,
            _reservation: reservation,
        } => {
            let error = CassieError::Execution(message);
            drop(reservation);
            error
        }
        ParameterAdmissionError::Semantic(diagnostic) if diagnostic.hint().is_some() => {
            let mut error =
                cassie_runtime::DiagnosticError::new(diagnostic.code(), diagnostic.message());
            if let Some(hint) = diagnostic.hint() {
                error = error.with_hint(hint);
            }
            error.into()
        }
        // The existing public error shape has no ownership/detail/SQLSTATE carrier.
        ParameterAdmissionError::Semantic(diagnostic) if diagnostic.code() == "0A000" => {
            CassieError::Unsupported(diagnostic.message())
        }
        ParameterAdmissionError::Semantic(diagnostic) if diagnostic.uses_execution_error() => {
            CassieError::Execution(diagnostic.message())
        }
        ParameterAdmissionError::Semantic(diagnostic) => CassieError::Planner(diagnostic.message()),
    }
}
