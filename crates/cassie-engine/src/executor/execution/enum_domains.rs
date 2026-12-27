//! Domains over a named enum: labels in their CHECK constraints (#2449).
//!
//! A constraint keeps its SQL text. An enum has few members, so a trial of the
//! constraint with each of them finds every label that the text names.

use super::QueryError;
use crate::catalog::{DomainTypeMeta, EnumTypeMeta};
use crate::types::typed::TypedValue;
use crate::types::{DataType, DomainCheck, EnumRef, EnumValue, Value};
use cassie_ddl::enum_view_text::{
    quote_identifier, quote_literal, replace_ranges, tokens, TokenKind,
};
use cassie_runtime::CassieError;

/// A label no enum has.
const LABEL_PROBE: &str = "__cassie_enum_label_probe__";
/// A type name that does not exist.
const TYPE_PROBE: &str = "cassie_enum_type_probe__";

/// The error of the constraint `sql` for a text that is no label of `base`.
fn unknown_label(sql: &str, base: &EnumRef) -> Option<CassieError> {
    let trial = DomainCheck {
        name: String::new(),
        sql: sql.to_owned(),
        validated: true,
    };
    let data_type = DataType::Enum(base.clone());
    base.members.iter().find_map(|member| {
        let value = EnumValue::new(base.clone(), member.member_id)?;
        crate::executor::filter::evaluate_check(
            &trial,
            &data_type,
            &Value::Typed(TypedValue::Enum(value)),
            None,
        )
        .err()
        .map(CassieError::from)
        .filter(|error| error.sql_state() == "22P02")
    })
}

/// Refuses a constraint of a domain over `base` that names an unknown label.
pub(super) fn validate_labels(sql: &str, base: &DataType) -> Result<(), QueryError> {
    match base {
        DataType::Enum(base) => unknown_label(sql, base).map_or(Ok(()), |error| Err(error.into())),
        _ => Ok(()),
    }
}

/// Lets the constraints of `domain` follow a renamed label of `current`. A text
/// that is compared as text keeps the old spelling, as in `PostgreSQL`.
pub(super) fn rename_label(
    domain: &mut DomainTypeMeta,
    current: &EnumTypeMeta,
    from: &str,
    to: &str,
) {
    let base = current.descriptor();
    for check in &mut domain.checks {
        let ranges = tokens(&check.sql)
            .into_iter()
            .filter(|token| token.kind == TokenKind::Literal && token.text == from)
            .filter(|token| {
                let probe = (token.start, token.end, quote_literal(LABEL_PROBE));
                unknown_label(&replace_ranges(&check.sql, &[probe]), &base).is_some()
            })
            .map(|token| (token.start, token.end, quote_literal(to)))
            .collect::<Vec<_>>();
        check.sql = replace_ranges(&check.sql, &ranges);
    }
}

/// Lets the constraints of `domain` follow a new name of the type `current`.
pub(super) fn rename_type(domain: &mut DomainTypeMeta, current: &EnumTypeMeta, to: &str) {
    let base = DataType::Enum(current.descriptor());
    for check in &mut domain.checks {
        let ranges = tokens(&check.sql)
            .into_iter()
            .filter(|token| token.kind == TokenKind::Identifier)
            .filter(|token| token.text == current.local_name())
            .filter(|token| {
                // An unknown name in the place of a type does not parse.
                let probe = (token.start, token.end, TYPE_PROBE.to_owned());
                crate::executor::filter::parse_check(&replace_ranges(&check.sql, &[probe]), &base)
                    .is_err()
            })
            .map(|token| (token.start, token.end, quote_identifier(to)))
            .collect::<Vec<_>>();
        check.sql = replace_ranges(&check.sql, &ranges);
    }
}
