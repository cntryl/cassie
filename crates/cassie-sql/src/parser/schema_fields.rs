#[cfg(test)]
use super::parse_data_type;
use super::schema_identifiers::parse_column_identifier;
use super::schema_references::{
    declare_foreign_key, parse_references_target, take_foreign_key_clauses,
};
use super::{
    parse_check_constraint, parse_constant_literal, tokenize_schema_field, FieldConstraint,
    FieldDefinition, SqlError,
};
use crate::declarations::DefaultSequenceOwnership;
use std::iter::Peekable;
use std::vec::IntoIter;

#[cfg(test)]
#[path = "schema_field_nullability_tests.rs"]
mod nullability_tests;

pub(super) fn parse_field_definition_for_table(
    raw: &str,
    table: Option<&str>,
) -> Result<FieldDefinition, SqlError> {
    if super::super::clauses::find_top_level_keyword_span(raw, 0, "collate").is_some() {
        return Err(SqlError::unsupported(
            "column collation metadata is not supported in this version".into(),
        ));
    }
    let mut parts = tokenize_schema_field(raw).into_iter().peekable();
    let name = parse_field_name(&mut parts)?;
    let type_token = parse_field_type_token(&mut parts, &name)?;
    let (data_type, serial_sequence) = parse_field_data_type(&type_token, table, &name)?;

    let mut constraint = FieldConstraint::new(name.clone());
    let mut saw_constraint = false;
    let mut saw_null = false;
    if let Some(sequence) = serial_sequence {
        saw_constraint = true;
        constraint.not_null = true;
        constraint.not_null_ownership = constraint.not_null_ownership.with_explicit();
        constraint.default_sequence = Some(sequence.clone());
        constraint.default_sequence_owned = DefaultSequenceOwnership::owned();
        constraint.default_expression = Some(
            crate::sequence_default::canonical_nextval_expression(&sequence),
        );
    }
    let mut pending_constraint_name: Option<String> = None;
    let mut further_rules = Vec::new();
    while let Some(token) = parts.next() {
        // A record holds one CHECK and one foreign key, so a further one of
        // either gets its own.
        let mut further = ((token.eq_ignore_ascii_case("references")
            && constraint.references_table.is_some())
            || (constraint.check.is_some() && check_expression_suffix(&token).is_some()))
        .then(|| FieldConstraint::new(name.clone()));
        apply_field_constraint(
            &token,
            &mut parts,
            further.as_mut().unwrap_or(&mut constraint),
            &mut pending_constraint_name,
            &mut saw_constraint,
            &mut saw_null,
        )?;
        further_rules.extend(further);
    }

    if constraint.identity.is_some() {
        let table = table.ok_or_else(|| SqlError::new("IDENTITY requires a table name".into()))?;
        super::schema_identity::attach_identity_sequence(&mut constraint, table, &name);
    }

    crate::catalog::column_storage::validate_column_storage(
        &data_type,
        constraint.storage,
        constraint.compression,
    )
    .map_err(SqlError::datatype_mismatch)?;

    if saw_null && constraint.not_null {
        return Err(SqlError::new(format!(
            "conflicting NULL/NOT NULL declarations for column '{name}'"
        )));
    }

    if !saw_constraint {
        return Ok(FieldDefinition {
            name: name.clone(),
            data_type,
            constraints: Vec::new(),
        });
    }

    let mut constraints = vec![constraint];
    crate::declarations::merge_constraint_set(&mut constraints, further_rules);
    Ok(FieldDefinition {
        name: name.clone(),
        data_type,
        constraints,
    })
}

fn parse_field_name(parts: &mut impl Iterator<Item = String>) -> Result<String, SqlError> {
    let name = parts
        .next()
        .ok_or_else(|| SqlError::new("invalid column definition".into()))?;
    let name = parse_column_identifier(name.trim())?;
    if name.is_empty() {
        return Err(SqlError::new("invalid column definition".into()));
    }
    Ok(name)
}

fn parse_field_type_token(
    parts: &mut std::iter::Peekable<impl Iterator<Item = String>>,
    name: &str,
) -> Result<String, SqlError> {
    let mut type_token = parts
        .next()
        .ok_or_else(|| SqlError::new(format!("missing data type for column '{name}'")))?
        .trim()
        .to_string();
    // Bit/character VARYING modifiers and DOUBLE PRECISION span schema tokens.
    if type_token.eq_ignore_ascii_case("bit")
        && parts.peek().is_some_and(|next| is_varying_type_token(next))
    {
        if let Some(varying) = parts.next() {
            type_token = format!("{type_token} {varying}");
        }
    }
    if type_token.eq_ignore_ascii_case("double")
        && parts
            .peek()
            .and_then(|next| next.split('[').next())
            .is_some_and(|word| word.trim().eq_ignore_ascii_case("precision"))
    {
        if let Some(precision) = parts.next() {
            type_token = format!("{type_token} {precision}");
        }
    }
    if type_token.eq_ignore_ascii_case("national")
        && parts
            .peek()
            .is_some_and(|next| next.eq_ignore_ascii_case("character"))
    {
        let character = parts
            .next()
            .ok_or_else(|| SqlError::new("NATIONAL CHARACTER requires VARYING".into()))?;
        let varying = parts
            .next_if(|next| is_varying_type_token(next))
            .ok_or_else(|| SqlError::new("NATIONAL CHARACTER requires VARYING".into()))?;
        type_token = format!("{type_token} {character} {varying}");
    } else if (type_token.eq_ignore_ascii_case("character")
        || type_token.eq_ignore_ascii_case("char")
        || type_token.eq_ignore_ascii_case("nchar"))
        && parts.peek().is_some_and(|next| is_varying_type_token(next))
    {
        if let Some(varying) = parts.next() {
            type_token = format!("{type_token} {varying}");
        }
    }
    let temporal_name = type_token
        .split_once('(')
        .map_or(type_token.as_str(), |(name, _)| name)
        .trim();
    if temporal_name.eq_ignore_ascii_case("time") || temporal_name.eq_ignore_ascii_case("timestamp")
    {
        if let Some(zone_modifier) = parts.next_if(|next| {
            next.eq_ignore_ascii_case("with") || next.eq_ignore_ascii_case("without")
        }) {
            let time = parts.next().ok_or_else(|| {
                SqlError::new(format!("{zone_modifier} must be followed by TIME ZONE"))
            })?;
            let zone = parts.next().ok_or_else(|| {
                SqlError::new(format!("{zone_modifier} TIME must be followed by ZONE"))
            })?;
            // `zone[]` is the last word of an array type.
            let zone_word = zone.split('[').next().unwrap_or_default();
            if !time.eq_ignore_ascii_case("time") || !zone_word.eq_ignore_ascii_case("zone") {
                return Err(SqlError::new(format!(
                    "unsupported temporal type qualifier '{zone_modifier} {time} {zone}'"
                )));
            }
            type_token = format!("{type_token} {zone_modifier} {time} {zone}");
        }
    }
    if parts
        .peek()
        .is_some_and(|next| is_sql_standard_array_suffix_token(next))
    {
        let suffix = parts
            .next()
            .ok_or_else(|| SqlError::new("missing SQL array type suffix".into()))?;
        let is_array_keyword = suffix.eq_ignore_ascii_case("array");
        type_token = format!("{type_token} {suffix}");
        if is_array_keyword
            && parts
                .peek()
                .is_some_and(|next| next.trim_start().starts_with('['))
        {
            let dimensions = parts
                .next()
                .ok_or_else(|| SqlError::new("missing SQL array dimensions".into()))?;
            type_token.push_str(&dimensions);
        }
    }
    if type_token.is_empty() {
        return Err(SqlError::new(format!(
            "missing data type for column '{name}'"
        )));
    }
    Ok(type_token)
}

fn is_sql_standard_array_suffix_token(token: &str) -> bool {
    let token = token.trim();
    token.eq_ignore_ascii_case("array")
        || token
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("array"))
            && token[5..].trim_start().starts_with('[')
}

fn is_varying_type_token(token: &str) -> bool {
    token.eq_ignore_ascii_case("varying")
        || token.get(..8).is_some_and(|prefix| {
            prefix.eq_ignore_ascii_case("varying(") || prefix.eq_ignore_ascii_case("varying[")
        })
}

/// One operand of a `DEFAULT` expression. It has several words when it is a `CASE`
/// or a literal after the name of its type, as in `DATE '2026-01-01'`.
fn default_operand(parts: &mut Peekable<IntoIter<String>>) -> Option<String> {
    // The names of some types have further words.
    const WORDS: [&str; 6] = ["precision", "varying", "with", "without", "time", "zone"];
    const UNITS: [&str; 7] = ["year", "month", "day", "hour", "minute", "second", "to"];
    let mut operand = parts.next()?;
    let is_literal = |token: &String| token.starts_with('\'');
    let further = if operand.eq_ignore_ascii_case("case") {
        let mut open = 1_usize;
        let end = parts.clone().position(|token| {
            if token.eq_ignore_ascii_case("case") {
                open += 1;
            } else if token.eq_ignore_ascii_case("end") {
                open -= 1;
            }
            open == 0
        });
        end.map_or(0, |end| end + 1)
    } else if operand.starts_with(|first: char| first.is_ascii_alphabetic()) {
        let words = parts
            .clone()
            .take_while(|token| WORDS.iter().any(|word| token.eq_ignore_ascii_case(word)))
            .count();
        if parts.clone().nth(words).as_ref().is_some_and(is_literal) {
            words + 1
        } else {
            0
        }
    } else {
        0
    };
    let is_interval = further > 0 && operand.eq_ignore_ascii_case("interval");
    for token in parts.by_ref().take(further) {
        operand.push(' ');
        operand.push_str(&token);
    }
    // `INTERVAL '1' DAY` and `INTERVAL '1-2' YEAR TO MONTH`.
    while let Some(unit) = parts
        .next_if(|token| is_interval && UNITS.iter().any(|unit| token.eq_ignore_ascii_case(unit)))
    {
        operand.push(' ');
        operand.push_str(&unit);
    }
    Some(operand)
}

/// The text of a `DEFAULT` expression, with the operators that join its operands.
fn default_expression(parts: &mut Peekable<IntoIter<String>>) -> Result<String, SqlError> {
    let mut value =
        default_operand(parts).ok_or_else(|| SqlError::new("DEFAULT requires a value".into()))?;
    while let Some(operator) = parts.next_if(|token| {
        matches!(
            token.as_str(),
            "||" | "+" | "-" | "*" | "/" | "%" | "^" | "::"
        )
    }) {
        let operand = default_operand(parts)
            .ok_or_else(|| SqlError::syntax("DEFAULT requires an operand".into()))?;
        value.push(' ');
        value.push_str(&operator);
        value.push(' ');
        value.push_str(&operand);
    }
    Ok(value)
}

fn apply_field_constraint(
    token: &str,
    parts: &mut Peekable<IntoIter<String>>,
    constraint: &mut FieldConstraint,
    pending_constraint_name: &mut Option<String>,
    saw_constraint: &mut bool,
    saw_null: &mut bool,
) -> Result<(), SqlError> {
    if is_column_storage_option(token) {
        *saw_constraint = true;
        return apply_column_storage_option(token, parts, constraint);
    }
    if let Some(suffix) = check_expression_suffix(token) {
        *saw_constraint = true;
        return apply_check_constraint(suffix, parts, constraint, pending_constraint_name);
    }
    match token.to_lowercase().as_str() {
        "constraint" => {
            let name = parts
                .next()
                .ok_or_else(|| SqlError::new("CONSTRAINT requires a name".into()))?;
            *pending_constraint_name = Some(super::schema_identifiers::parse_identifier(&name)?);
        }
        "not"
            if (constraint.primary_key || constraint.unique)
                && parts
                    .peek()
                    .is_some_and(|next| next.eq_ignore_ascii_case("deferrable")) =>
        {
            apply_not_deferrable_timing(parts, saw_constraint)?;
        }
        "not" => apply_not_null_constraint(token, parts, constraint, saw_constraint)?,
        "initially" if constraint.primary_key || constraint.unique => {
            *saw_constraint = true;
            apply_initially_immediate_timing(parts)?;
        }
        "deferrable" if constraint.primary_key || constraint.unique => {
            return Err(SqlError::unsupported(
                "DEFERRABLE constraints are not supported".into(),
            ));
        }
        "null" => {
            *saw_null = true;
            *pending_constraint_name = None;
        }
        "unique" => {
            *saw_constraint = true;
            constraint.unique = true;
            // A second UNIQUE is the same rule, which keeps the first name.
            let declared = pending_constraint_name.take();
            constraint.unique_name = constraint.unique_name.take().or(declared);
            constraint.unique_ordinal = Some(1);
        }
        "nulls" => {
            constraint.unique_null_policy =
                parse_field_unique_null_policy(parts, constraint.unique)?;
        }
        "primary" => {
            let next = parts
                .next()
                .ok_or_else(|| SqlError::new("PRIMARY must be followed by KEY".into()))?;
            if !next.eq_ignore_ascii_case("key") {
                return Err(SqlError::new(format!(
                    "unsupported constraint '{token} {next}'"
                )));
            }
            *saw_constraint = true;
            constraint.not_null = true;
            constraint.not_null_ownership = constraint.not_null_ownership.with_primary_key();
            constraint.primary_key = true;
            constraint.primary_key_name = pending_constraint_name.take();
            constraint.primary_key_ordinal = Some(1);
        }
        "key" => return Err(SqlError::new("KEY without PRIMARY".to_string())),
        "default" => {
            require_unassigned_column(constraint)?;
            *saw_constraint = true;
            let value = default_expression(parts)?;
            apply_default_constraint(constraint, &value)?;
        }
        "references" => {
            *saw_constraint = true;
            apply_references_constraint(parts, constraint, pending_constraint_name)?;
        }
        "generated" => {
            require_unassigned_column(constraint)?;
            *saw_constraint = true;
            super::schema_identity::parse_generated_clause(parts, constraint)?;
        }
        token if token.starts_with('(') && constraint.identity.is_some() => {
            constraint.identity_options =
                Some(super::schema_identity::parse_identity_options(token)?);
        }
        other => return Err(SqlError::new(format!("unsupported constraint '{other}'"))),
    }
    Ok(())
}

fn require_unassigned_column(constraint: &FieldConstraint) -> Result<(), SqlError> {
    if constraint.identity.is_some()
        || constraint.generated.is_some()
        || constraint.default_value.is_some()
        || constraint.default_expression.is_some()
        || constraint.default_sequence.is_some()
    {
        return Err(SqlError::syntax(format!(
            "multiple value definitions for column \"{}\"",
            constraint.field
        )));
    }
    Ok(())
}

/// Reads an inline `REFERENCES`. The column list may touch the table name and
/// the actions, so the rest of the declaration is read as one text and what
/// follows the table is split into tokens again.
fn apply_references_constraint(
    parts: &mut Peekable<IntoIter<String>>,
    constraint: &mut FieldConstraint,
    pending_constraint_name: &mut Option<String>,
) -> Result<(), SqlError> {
    let clause = parts.by_ref().collect::<Vec<_>>().join(" ");
    let (table, targets, rest) = parse_references_target(&clause)?;
    *parts = tokenize_schema_field(rest).into_iter().peekable();
    let clauses = take_foreign_key_clauses(parts, false)?;
    constraint.foreign_key_name = pending_constraint_name.take();
    let field = [constraint.field.clone()];
    declare_foreign_key(constraint, &field, (table, targets), clauses)
}

/// Column declaration tokens keep text next to an opening parenthesis together.
fn check_expression_suffix(token: &str) -> Option<&str> {
    let prefix = token.get(.."check".len())?;
    let suffix = &token[prefix.len()..];
    (prefix.eq_ignore_ascii_case("check") && (suffix.is_empty() || suffix.starts_with('(')))
        .then_some(suffix)
}

fn apply_check_constraint(
    suffix: &str,
    parts: &mut Peekable<IntoIter<String>>,
    constraint: &mut FieldConstraint,
    pending_constraint_name: &mut Option<String>,
) -> Result<(), SqlError> {
    let mut expression = if suffix.is_empty() {
        parts
            .next()
            .ok_or_else(|| SqlError::new("CHECK requires an expression".into()))?
    } else {
        suffix.to_string()
    };
    // An attribute of the CHECK stays with it, so that it is refused by name.
    let mut ahead = parts.clone();
    let first = ahead.next().unwrap_or_default();
    if first.eq_ignore_ascii_case("enforced") {
        expression = format!("{expression} {first}");
    } else if first.eq_ignore_ascii_case("not") {
        let second = ahead.next().unwrap_or_default();
        if second.eq_ignore_ascii_case("valid") || second.eq_ignore_ascii_case("enforced") {
            expression = format!("{expression} {first} {second}");
        }
    }
    let mut check = parse_check_constraint(&expression)?;
    check.own_by(&constraint.field);
    constraint.check = Some(check);
    constraint.definition_semantics_version = constraint.definition_semantics_version.max(1);
    constraint.check_name = pending_constraint_name.take();
    Ok(())
}

fn apply_not_null_constraint(
    token: &str,
    parts: &mut impl Iterator<Item = String>,
    constraint: &mut FieldConstraint,
    saw_constraint: &mut bool,
) -> Result<(), SqlError> {
    let next = parts
        .next()
        .ok_or_else(|| SqlError::new("NOT must be followed by NULL".into()))?;
    if !next.eq_ignore_ascii_case("null") {
        return Err(SqlError::new(format!(
            "unsupported constraint '{token} {next}'"
        )));
    }
    *saw_constraint = true;
    constraint.not_null = true;
    constraint.not_null_ownership = constraint.not_null_ownership.with_explicit();
    Ok(())
}

fn apply_not_deferrable_timing(
    parts: &mut Peekable<IntoIter<String>>,
    saw_constraint: &mut bool,
) -> Result<(), SqlError> {
    let deferrable = parts
        .next()
        .ok_or_else(|| SqlError::new("NOT must be followed by DEFERRABLE".into()))?;
    if !deferrable.eq_ignore_ascii_case("deferrable") {
        return Err(SqlError::unsupported(
            "DEFERRABLE constraints are not supported".into(),
        ));
    }
    *saw_constraint = true;
    if parts
        .next_if(|next| next.eq_ignore_ascii_case("initially"))
        .is_some()
    {
        apply_initially_immediate_timing(parts)?;
    }
    Ok(())
}

fn apply_initially_immediate_timing(
    parts: &mut impl Iterator<Item = String>,
) -> Result<(), SqlError> {
    let timing = parts
        .next()
        .ok_or_else(|| SqlError::new("INITIALLY requires IMMEDIATE or DEFERRED".into()))?;
    if !timing.eq_ignore_ascii_case("immediate") {
        return Err(SqlError::unsupported(
            "INITIALLY DEFERRED constraints are not supported".into(),
        ));
    }
    Ok(())
}

/// Records `STORAGE <strategy>` or `COMPRESSION <method>` as catalog metadata.
fn apply_column_storage_option(
    token: &str,
    parts: &mut impl Iterator<Item = String>,
    constraint: &mut FieldConstraint,
) -> Result<(), SqlError> {
    let value = parts
        .next()
        .ok_or_else(|| SqlError::syntax(format!("{token} requires a value")))?;
    let value = super::schema_identifiers::parse_identifier(&value)?;
    if token.eq_ignore_ascii_case("storage") {
        constraint.storage = cassie_core::catalog::column_storage::ColumnStorage::parse(&value)
            .map_err(SqlError::invalid_parameter_value)?;
    } else {
        constraint.compression =
            cassie_core::catalog::column_storage::ColumnCompression::parse(&value)
                .map_err(SqlError::invalid_parameter_value)?;
    }
    Ok(())
}

fn is_column_storage_option(token: &str) -> bool {
    token.eq_ignore_ascii_case("storage") || token.eq_ignore_ascii_case("compression")
}

fn parse_field_unique_null_policy(
    parts: &mut impl Iterator<Item = String>,
    unique: bool,
) -> Result<cassie_core::catalog::declarations::UniqueNullPolicy, SqlError> {
    if !unique {
        return Err(SqlError::unsupported(
            "NULLS [NOT] DISTINCT requires a UNIQUE constraint".to_string(),
        ));
    }
    let next = parts
        .next()
        .ok_or_else(|| SqlError::new("NULLS requires DISTINCT or NOT DISTINCT".into()))?;
    if next.eq_ignore_ascii_case("not") {
        let distinct = parts
            .next()
            .ok_or_else(|| SqlError::new("NULLS NOT requires DISTINCT".into()))?;
        if !distinct.eq_ignore_ascii_case("distinct") {
            return Err(SqlError::new("NULLS NOT requires DISTINCT".into()));
        }
        Ok(cassie_core::catalog::declarations::UniqueNullPolicy::NotDistinct)
    } else if next.eq_ignore_ascii_case("distinct") {
        Ok(cassie_core::catalog::declarations::UniqueNullPolicy::Distinct)
    } else {
        Err(SqlError::new(
            "NULLS requires DISTINCT or NOT DISTINCT".into(),
        ))
    }
}

pub(super) fn apply_default_constraint(
    constraint: &mut FieldConstraint,
    raw: &str,
) -> Result<(), SqlError> {
    crate::definition_guard::expression_sql(raw)
        .map_err(|error| SqlError::unsupported(error.to_string()))?;

    if let Some(sequence) = crate::sequence_default::parse_nextval_default_expression(raw) {
        constraint.default_value = None;
        constraint.default_sequence = Some(sequence.clone());
        constraint.default_sequence_owned = DefaultSequenceOwnership::shared();
        constraint.default_expression = Some(
            crate::sequence_default::canonical_nextval_expression(&sequence),
        );
        return Ok(());
    }

    if let Some(expression) = crate::default_expression::parse_volatile_default_expression(raw) {
        constraint.default_value = None;
        constraint.default_expression = Some(expression);
        constraint.default_sequence = None;
        return Ok(());
    }

    if crate::definition_guard::null_safe_default(raw) {
        constraint.definition_semantics_version = constraint.definition_semantics_version.max(1);
        constraint.default_value = None;
        constraint.default_expression = Some(raw.trim().to_string());
        constraint.default_sequence = None;
        return Ok(());
    }
    // A literal takes the type of its column, as in INSERT. A decimal number is
    // folded as an expression, which keeps every digit.
    let literal = parse_constant_literal(raw)
        .ok()
        .filter(|literal| !literal.is_f64());
    if let Some(literal) = literal {
        constraint.default_value = Some(literal);
        constraint.default_expression = None;
        constraint.default_sequence = None;
        return Ok(());
    }
    if let Ok(expression) = crate::parser::parse_expression(raw) {
        if crate::default_expression::is_constant(&expression) {
            constraint.default_value = None;
            constraint.default_expression = Some(raw.trim().to_owned());
            constraint.default_sequence = None;
            return Ok(());
        }
    }
    constraint.default_value = Some(parse_constant_literal(raw).map_err(|_| {
        SqlError::unsupported(format!(
            "DEFAULT {} is not supported: use a constant, nextval(...), now(), CURRENT_TIMESTAMP, LOCALTIMESTAMP, CURRENT_DATE or gen_random_uuid()",
            raw.trim()
        ))
    })?);
    constraint.default_expression = None;
    constraint.default_sequence = None;
    Ok(())
}

fn parse_field_data_type(
    raw: &str,
    table: Option<&str>,
    field: &str,
) -> Result<(cassie_core::types::DataType, Option<String>), SqlError> {
    match raw.to_ascii_lowercase().as_str() {
        "smallserial" | "serial2" => {
            let table =
                table.ok_or_else(|| SqlError::new("SMALLSERIAL requires a table name".into()))?;
            Ok((
                cassie_core::types::DataType::SmallInt,
                Some(crate::sequence_default::serial_sequence_name(table, field)),
            ))
        }
        "serial" | "serial4" => {
            let table =
                table.ok_or_else(|| SqlError::new("SERIAL requires a table name".into()))?;
            Ok((
                cassie_core::types::DataType::Int,
                Some(crate::sequence_default::serial_sequence_name(table, field)),
            ))
        }
        "bigserial" | "serial8" => {
            let table =
                table.ok_or_else(|| SqlError::new("BIGSERIAL requires a table name".into()))?;
            Ok((
                cassie_core::types::DataType::BigInt,
                Some(crate::sequence_default::serial_sequence_name(table, field)),
            ))
        }
        _ => crate::parser::domain_scope::parse_declared_data_type(raw)
            .map(|data_type| (data_type, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_field_type_token;

    #[test]
    fn should_parse_sql_standard_array_type_suffixes_without_declared_bounds() {
        // Arrange
        let declarations = [
            "value INTEGER ARRAY[4]",
            "value INTEGER ARRAY",
            "value INTEGER ARRAY [4]",
            "value VARCHAR(12) ARRAY[4]",
            "value pg_catalog.int4 ARRAY[4]",
        ];
        let expected = [
            cassie_core::types::DataType::Array(Box::new(cassie_core::types::DataType::Int)),
            cassie_core::types::DataType::Array(Box::new(cassie_core::types::DataType::Int)),
            cassie_core::types::DataType::Array(Box::new(cassie_core::types::DataType::Int)),
            cassie_core::types::DataType::Array(Box::new(cassie_core::types::DataType::Varchar {
                length: Some(12),
            })),
            cassie_core::types::DataType::Array(Box::new(cassie_core::types::DataType::Int)),
        ];

        // Act
        let parsed = declarations.map(|declaration| {
            super::parse_field_definition_for_table(declaration, None)
                .expect("parse SQL-standard array declaration")
                .data_type
        });

        // Assert
        for (data_type, expected) in parsed.into_iter().zip(expected) {
            assert_eq!(data_type, expected);
        }
        assert!(super::parse_data_type("INTEGER ARRAY[not-a-number]").is_err());
        assert!(super::parse_data_type("INTEGER ARRAY[4] trailing").is_err());
        assert!(super::parse_data_type("INTEGER[] ARRAY[4]").is_err());
        assert!(super::parse_data_type("JSONPATH ARRAY[4]").is_err());
        let quoted_type = super::parse_data_type("\"custom array\"")
            .expect_err("quoted type name is not an array suffix");
        assert!(!quoted_type
            .to_string()
            .contains("SQL array type dimensions"));
        let unicode_type =
            super::parse_data_type("\"café array\"").expect_err("unknown quoted Unicode type name");
        assert!(!unicode_type
            .to_string()
            .contains("SQL array type dimensions"));
        let escaped_quoted_type = super::parse_data_type("\"custom\"\" array\"")
            .expect_err("unknown quoted type name with an escaped quote");
        assert!(!escaped_quoted_type
            .to_string()
            .contains("SQL array type dimensions"));
        for not_a_suffix in [
            "INTEGERARRAY[4]",
            "INTEGER ARRAY[4] ARRAY[5]",
            "VARCHAR(12 ARRAY[4])",
            "\"custom array\" ARRAY[4]",
        ] {
            let error = super::parse_data_type(not_a_suffix)
                .expect_err("only one final top-level ARRAY suffix is supported");
            assert!(!error.to_string().contains("SQL array type dimensions"));
        }
    }

    #[test]
    fn should_join_varying_only_at_the_type_name_boundary() {
        // Arrange
        let accepted = [
            ("bit", "varying", "bit varying"),
            ("bit", "VARYING(4)", "bit VARYING(4)"),
            ("character", "varying(4)", "character varying(4)"),
            ("nchar", "VARYING(4)", "nchar VARYING(4)"),
        ];
        let rejected = [
            ("bit", "varying_extra(4)"),
            ("character", "varying_extra(4)"),
        ];

        // Act
        let accepted_results = accepted.map(|(type_name, modifier, expected)| {
            let mut parts = [type_name.to_owned(), modifier.to_owned()]
                .into_iter()
                .peekable();
            let parsed = parse_field_type_token(&mut parts, "value").unwrap();
            (expected, parsed, parts.next())
        });
        let rejected_results = rejected.map(|(type_name, modifier)| {
            let mut parts = [type_name.to_owned(), modifier.to_owned()]
                .into_iter()
                .peekable();
            let parsed = parse_field_type_token(&mut parts, "value").unwrap();
            (type_name, modifier, parsed, parts.next())
        });

        // Assert
        for (expected, parsed, remaining) in accepted_results {
            assert_eq!(parsed, expected);
            assert!(remaining.is_none());
        }
        for (type_name, modifier, parsed, remaining) in rejected_results {
            assert_eq!(parsed, type_name);
            assert_eq!(remaining.as_deref(), Some(modifier));
        }
    }
}
