//! Domain constraint evaluation and casts into domain types (#828).

use std::collections::HashMap;

use super::{cast_scalar, eval_scalar_with_context, EvalContext, ScalarValue};
use crate::executor::batch::BatchRow;
use crate::executor::QueryError;
use crate::types::domain::DOMAIN_VALUE_COLUMN;
use crate::types::{DataType, DomainCheck, DomainType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::DiagnosticError;

/// How a value failed its domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DomainViolation {
    /// The domain is NOT NULL and the value is SQL NULL.
    NotNull,
    /// The named CHECK constraint evaluated to false.
    Check(String),
}

impl DomainViolation {
    /// The PostgreSQL diagnostic for this violation of `domain`.
    pub(crate) fn into_error(self, domain: &DomainType) -> DiagnosticError {
        match self {
            Self::NotNull => DiagnosticError::new(
                "23502",
                format!("domain {} does not allow null values", domain.name),
            ),
            Self::Check(constraint) => DiagnosticError::new(
                "23514",
                format!(
                    "value for domain {} violates check constraint \"{constraint}\"",
                    domain.name
                ),
            ),
        }
    }
}

fn general(message: String) -> QueryError {
    QueryError::Cassie(CassieError::from(DiagnosticError::new("XX000", message)))
}

/// Parses a CHECK of a domain over `base`, where the name of an enum `base` is a
/// type.
pub(crate) fn parse_check(
    sql: &str,
    base: &DataType,
) -> Result<crate::sql::ast::Expr, crate::sql::SqlError> {
    let DataType::Enum(base) = base else {
        return crate::sql::parser::parse_expression(sql);
    };
    let base = base.clone();
    let resolver = std::rc::Rc::new(move |raw: &str| {
        let path = crate::sql::ColumnIdentifierPath::parse(raw).ok()?;
        (path.final_name() == base.name).then(|| base.clone())
    });
    crate::sql::parser::with_enum_scope(resolver, || crate::sql::parser::parse_expression(sql))
}

/// Evaluates one CHECK constraint against `value`. A CHECK passes when its
/// expression is true or NULL, as in PostgreSQL. A cast in it can name the enum
/// `base`. `controls` give the clock and time zone of the statement.
///
/// # Errors
/// Returns an error when the stored expression no longer parses, is not
/// boolean, or fails to evaluate.
pub(crate) fn evaluate_check(
    check: &DomainCheck,
    base: &DataType,
    value: &Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<bool, QueryError> {
    let expression = parse_check(&check.sql, base).map_err(|error| {
        general(format!(
            "domain constraint \"{}\" has an invalid expression: {error}",
            check.name
        ))
    })?;
    let row = BatchRow::new(vec![(DOMAIN_VALUE_COLUMN.to_owned().into(), value.clone())]);
    let result = eval_scalar_with_context(
        &row,
        &expression,
        EvalContext {
            params: &[],
            search_context: None,
            user_functions: &HashMap::new(),
            local_args: None,
            session: None,
            exists: None,
            controls,
            memory: None,
            deletion_memory: None,
            results: None,
        },
    )?;
    match result {
        ScalarValue::Bool(passes) => Ok(passes),
        ScalarValue::Null => Ok(true),
        _ => Err(QueryError::Cassie(CassieError::from(DiagnosticError::new(
            "42804",
            format!(
                "argument of domain constraint \"{}\" must be type boolean",
                check.name
            ),
        )))),
    }
}

/// The first constraint of `domain` that `value` violates: NOT NULL first, then
/// the CHECK constraints in name order, as PostgreSQL evaluates them.
///
/// # Errors
/// Returns an error when a constraint expression cannot be evaluated.
pub(crate) fn first_violation(
    domain: &DomainType,
    value: &Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<DomainViolation>, QueryError> {
    if domain.not_null && matches!(value, Value::Null) {
        return Ok(Some(DomainViolation::NotNull));
    }
    let mut checks = domain.checks.iter().collect::<Vec<_>>();
    checks.sort_by(|left, right| left.name.cmp(&right.name));
    for check in checks {
        if !evaluate_check(check, &domain.base, value, controls)? {
            return Ok(Some(DomainViolation::Check(check.name.clone())));
        }
    }
    Ok(None)
}

fn enforce(
    domain: &DomainType,
    value: &Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), QueryError> {
    match first_violation(domain, value, controls)? {
        Some(violation) => Err(QueryError::Cassie(CassieError::from(
            violation.into_error(domain),
        ))),
        None => Ok(()),
    }
}

/// `value::domain`: casts to the base type, then enforces the domain.
pub(super) fn cast(
    value: &ScalarValue,
    domain: &DomainType,
    controls: Option<&QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    let cast = cast_scalar(value, &domain.base, controls)?;
    enforce(domain, &cast.to_value(), controls)?;
    Ok(cast)
}

/// `NULL::domain`: NOT NULL and CHECK constraints apply to NULL as well.
pub(super) fn cast_null(
    domain: &DomainType,
    controls: Option<&QueryExecutionControls>,
) -> Result<ScalarValue, QueryError> {
    enforce(domain, &Value::Null, controls)?;
    Ok(ScalarValue::Null)
}
