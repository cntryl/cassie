//! `GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY [ ( sequence options ) ]`.
use super::sequence_options::{parse_sequence_clauses, SequenceClauseRules};
use super::{FieldConstraint, SqlError};
use crate::declarations::{ConstraintCheck, ConstraintOperator, DefaultSequenceOwnership};
use cassie_core::catalog::declarations::{IdentityGeneration, SequenceOptions};
use std::iter::Peekable;
use std::vec::IntoIter;

/// Parses the clause after `GENERATED`.
pub(super) fn parse_identity_clause(
    parts: &mut impl Iterator<Item = String>,
) -> Result<(IdentityGeneration, Option<SequenceOptions>), SqlError> {
    let generation = parse_generation(parts)?;
    let mut expect = |keyword: &str| {
        parts
            .next()
            .filter(|token| token.eq_ignore_ascii_case(keyword))
            .ok_or_else(|| SqlError::new(format!("GENERATED requires {}", keyword.to_uppercase())))
    };
    expect("as")?;
    expect("identity")?;
    Ok((generation, None))
}

/// Parses what follows `GENERATED` in a column definition: an identity, or the
/// expression of a stored generated column.
pub(super) fn parse_generated_clause(
    parts: &mut Peekable<IntoIter<String>>,
    constraint: &mut FieldConstraint,
) -> Result<(), SqlError> {
    let generation = parse_generation(parts)?;
    let keyword = parts.next().filter(|token| {
        token.eq_ignore_ascii_case("as")
            || token
                .get(..3)
                .is_some_and(|start| start.eq_ignore_ascii_case("as("))
    });
    let keyword = keyword.ok_or_else(|| SqlError::new("GENERATED requires AS".into()))?;
    let expression = match keyword.get(2..).filter(|rest| !rest.is_empty()) {
        Some(expression) => expression.to_owned(),
        None => parts
            .next()
            .ok_or_else(|| SqlError::new("GENERATED requires an expression or IDENTITY".into()))?,
    };
    if expression.eq_ignore_ascii_case("identity") {
        constraint.identity = Some(generation);
        return Ok(());
    }
    if generation == IdentityGeneration::ByDefault {
        return Err(SqlError::syntax(
            "for a generated column, GENERATED ALWAYS must be specified".into(),
        ));
    }
    let (expression, attached) = expression
        .rfind(')')
        .filter(|_| expression.starts_with('('))
        .map(|end| expression.split_at(end + 1))
        .ok_or_else(|| {
            SqlError::syntax("the expression of a generated column must be parenthesized".into())
        })?;
    let stored = if attached.is_empty() {
        parts
            .next_if(|token| token.eq_ignore_ascii_case("stored"))
            .is_some()
    } else {
        attached.eq_ignore_ascii_case("stored")
    };
    if !stored {
        return Err(SqlError::unsupported(
            "virtual generated columns are not supported: declare the column STORED".into(),
        ));
    }
    constraint.definition_semantics_version = crate::definition_guard::GENERATED_COLUMNS_VERSION;
    constraint.generated = Some(Box::new(ConstraintCheck {
        field: constraint.field.clone(),
        field_cast: None,
        value_cast: None,
        operator: ConstraintOperator::Expression,
        value: serde_json::Value::Null,
        bound_expression: Some(Box::new(crate::parser::parse_expression(
            &expression[1..expression.len() - 1],
        )?)),
    }));
    Ok(())
}

/// `ALWAYS` or `BY DEFAULT`.
pub(super) fn parse_generation(
    parts: &mut impl Iterator<Item = String>,
) -> Result<IdentityGeneration, SqlError> {
    let token = parts
        .next()
        .ok_or_else(|| SqlError::new("GENERATED requires ALWAYS or BY DEFAULT".into()))?;
    if token.eq_ignore_ascii_case("always") {
        return Ok(IdentityGeneration::Always);
    }
    if token.eq_ignore_ascii_case("by")
        && parts
            .next()
            .is_some_and(|next| next.eq_ignore_ascii_case("default"))
    {
        return Ok(IdentityGeneration::ByDefault);
    }
    Err(SqlError::new(
        "GENERATED requires ALWAYS or BY DEFAULT".into(),
    ))
}

/// Parses a parenthesized identity option list such as `(START WITH 5)`.
pub(super) fn parse_identity_options(token: &str) -> Result<SequenceOptions, SqlError> {
    let inner = token
        .trim()
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
        .ok_or_else(|| SqlError::new("identity options must be parenthesized".into()))?;
    parse_sequence_clauses(
        inner,
        SequenceClauseRules {
            allow_restart: false,
            allow_owned_by: false,
            allow_persistence: false,
            statement: "identity column",
        },
    )
    .map(|clauses| clauses.options)
}

/// Gives an identity column its owned sequence and generated default.
pub(super) fn attach_identity_sequence(constraint: &mut FieldConstraint, table: &str, field: &str) {
    let sequence = crate::sequence_default::serial_sequence_name(table, field);
    constraint.not_null = true;
    constraint.not_null_ownership = constraint.not_null_ownership.with_explicit();
    constraint.default_sequence = Some(sequence.clone());
    constraint.default_sequence_owned = DefaultSequenceOwnership::owned();
    constraint.default_expression = Some(crate::sequence_default::canonical_nextval_expression(
        &sequence,
    ));
}
