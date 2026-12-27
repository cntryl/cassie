//! The actions of `ALTER TABLE`. As in PostgreSQL the word `COLUMN` is
//! optional. An action is told apart by whole words, so a column such as
//! `constraint_id` or `total` is not read as the start of a clause.

use super::super::expr::split_csv;
use super::super::lexical::{pattern_end, strip_keyword_suffix};
use super::{
    parse_add_constraint, parse_alter_column_operation, parse_column_reference,
    parse_field_definition_for_table, parse_identifier, parse_if_exists, parse_if_not_exists,
    parse_relation_path, parse_rename_column_operand, schema_access_methods,
    schema_constraint_diagnostics, starts_with_keyword, take_leading_name, AlterTableOperation,
    SqlError,
};
use crate::ast::OwnerTarget;

pub(in crate::parser) fn parse_owner_confirmation(
    raw: &str,
    target: OwnerTarget,
) -> Option<Result<AlterTableOperation, SqlError>> {
    let raw = raw.trim();
    let end = pattern_end(raw, 0, "owner to")?;
    let role = raw[end..].trim();
    if role.is_empty() {
        return Some(Err(SqlError::syntax(
            "OWNER TO requires a role name".into(),
        )));
    }
    Some(
        super::schema_identifiers::parse_column_identifier(role)
            .map(|role| AlterTableOperation::ConfirmOwner { target, role }),
    )
}

pub(super) fn parse_alter_table_operation(
    table: &str,
    raw: &str,
) -> Result<AlterTableOperation, SqlError> {
    let actions = split_csv(raw);
    if actions.len() > 1 {
        return parse_several(table, raw, actions);
    }
    if starts_with_keyword(raw, "set access method") {
        return parse_set_access_method(raw);
    }
    if let Some(end) = pattern_end(raw, 0, "add") {
        let rest = raw[end..].trim_start();
        if adds_a_constraint(rest) {
            return parse_add_table_constraint(raw, rest);
        }
        return parse_add_column(table, without_column_keyword(rest));
    }
    if let Some(end) = pattern_end(raw, 0, "validate constraint") {
        let name = parse_identifier(raw[end..].trim())?;
        if name.is_empty() {
            return Err(SqlError::syntax(
                "VALIDATE CONSTRAINT requires a constraint name".into(),
            ));
        }
        return Ok(AlterTableOperation::ValidateConstraint { name });
    }
    if let Some(end) = pattern_end(raw, 0, "drop") {
        let rest = raw[end..].trim_start();
        return match pattern_end(rest, 0, "constraint") {
            Some(end) => parse_drop_constraint(rest[end..].trim()),
            None => parse_drop_column(without_column_keyword(rest)),
        };
    }
    if let Some(end) = pattern_end(raw, 0, "rename") {
        let rest = raw[end..].trim_start();
        if let Some(end) = pattern_end(rest, 0, "to") {
            return parse_rename_table(rest[end..].trim());
        }
        if let Some(end) = pattern_end(rest, 0, "constraint") {
            return parse_rename_constraint(&rest[end..]);
        }
        return parse_rename_column(without_column_keyword(rest));
    }
    if let Some(end) = pattern_end(raw, 0, "alter") {
        let rest = raw[end..].trim_start();
        if starts_with_keyword(rest, "constraint") {
            return Err(unsupported());
        }
        return parse_alter_column_operation(without_column_keyword(rest));
    }
    if starts_with_keyword(raw, "set schema") {
        return parse_set_schema(raw);
    }
    for (word, resets) in [("set", false), ("reset", true)] {
        let list = pattern_end(raw, 0, word)
            .map(|end| raw[end..].trim())
            .and_then(|list| list.strip_prefix('(')?.strip_suffix(')'));
        if let Some(list) = list {
            let names = if resets {
                super::schema_storage_parameters::reset(list)?
            } else {
                super::schema_storage_parameters::ignored(
                    &super::schema_indexes::parse_index_option_assignments(list)?,
                )?
            };
            return Ok(AlterTableOperation::IgnoredStorageParameters { names });
        }
    }

    Err(unsupported())
}

fn unsupported() -> SqlError {
    SqlError::new("unsupported ALTER TABLE operation".into())
}

fn without_column_keyword(raw: &str) -> &str {
    pattern_end(raw, 0, "column").map_or(raw, |end| raw[end..].trim_start())
}

/// Whether `ADD` introduces a table constraint. PostgreSQL reserves the first
/// words of a constraint, so none of them names a column; `EXCLUDE` can, unless
/// its method or its list follows.
fn adds_a_constraint(rest: &str) -> bool {
    ["constraint", "primary", "unique", "foreign", "check"]
        .iter()
        .any(|word| starts_with_keyword(rest, word))
        || pattern_end(rest, 0, "exclude").is_some_and(|end| {
            let after = rest[end..].trim_start();
            after.starts_with('(') || starts_with_keyword(after, "using")
        })
}

fn parse_several(
    table: &str,
    raw: &str,
    actions: Vec<&str>,
) -> Result<AlterTableOperation, SqlError> {
    let operations = actions
        .into_iter()
        .map(|action| {
            let action = action.trim();
            parse_alter_table_operation(table, action).map_err(|error| error.within(raw, action))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if operations
        .iter()
        .any(|operation| matches!(operation, AlterTableOperation::SetAccessMethod { .. }))
    {
        return Err(SqlError::unsupported(
            "ALTER TABLE SET ACCESS METHOD cannot be combined with other actions".to_string(),
        ));
    }
    if operations
        .iter()
        .any(|operation| matches!(operation, AlterTableOperation::RenameConstraint { .. }))
    {
        return Err(SqlError::syntax(
            "RENAME CONSTRAINT cannot be combined with other actions".into(),
        ));
    }
    Ok(AlterTableOperation::Multiple { operations })
}

fn parse_set_access_method(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let clause = raw["set access method".len()..].trim_start();
    let (method, trailing) = schema_access_methods::take_access_method_identifier(clause)?;
    let access_method = schema_access_methods::parse_alter_table_access_method(method)?;
    if !trailing.trim().is_empty() {
        return Err(SqlError::new(
            "unexpected tokens after ALTER TABLE access method".to_string(),
        ));
    }
    Ok(AlterTableOperation::SetAccessMethod { access_method })
}

/// `ADD` of a table constraint; `EXCLUDE` is refused.
fn parse_add_table_constraint(raw: &str, rest: &str) -> Result<AlterTableOperation, SqlError> {
    if starts_with_keyword(rest, "exclude") {
        return Err(unsupported());
    }
    parse_add_constraint(raw)
        .map_err(|error| schema_constraint_diagnostics::primary_key_timing_error(raw, error))
}

/// `raw` is what follows `ADD [COLUMN]`.
fn parse_add_column(table: &str, raw: &str) -> Result<AlterTableOperation, SqlError> {
    let (if_not_exists, field_def) = parse_if_not_exists(raw.trim());
    let definition = parse_field_definition_for_table(field_def, Some(table))?;
    Ok(AlterTableOperation::AddColumn {
        field: definition.name,
        data_type: definition.data_type,
        if_not_exists,
        constraints: definition.constraints,
    })
}

/// `raw` is what follows `DROP CONSTRAINT`.
fn parse_drop_constraint(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let (if_exists, rest) = parse_if_exists(raw);
    let name = parse_identifier(rest)?;
    if name.is_empty() {
        return Err(SqlError::new(
            "DROP CONSTRAINT requires a constraint name".into(),
        ));
    }
    Ok(AlterTableOperation::DropConstraint { name, if_exists })
}

/// `raw` is what follows `RENAME CONSTRAINT`.
fn parse_rename_constraint(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let name = |raw: &str| {
        // One name, which only quotes let hold other characters.
        let is_name = raw.starts_with('"')
            || !raw.is_empty()
                && raw
                    .chars()
                    .all(|part| part.is_alphanumeric() || matches!(part, '_' | '$'));
        if is_name {
            parse_identifier(raw)
        } else {
            Err(SqlError::syntax(format!("invalid constraint name '{raw}'")))
        }
    };
    let (from, rest) = take_leading_name(raw.trim());
    let rest = rest.trim_start();
    let end = pattern_end(rest, 0, "to")
        .ok_or_else(|| SqlError::syntax("RENAME CONSTRAINT requires TO".into()))?;
    let (to, trailing) = take_leading_name(rest[end..].trim());
    if !trailing.is_empty() {
        return Err(SqlError::syntax(
            "RENAME CONSTRAINT supports only one new name".into(),
        ));
    }
    Ok(AlterTableOperation::RenameConstraint {
        from: name(from)?,
        to: name(to)?,
    })
}

/// `raw` is what follows `DROP [COLUMN]`.
fn parse_drop_column(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let (if_exists, rest) = parse_if_exists(raw.trim());
    // A column may itself be named CASCADE or RESTRICT: it is the whole rest.
    let before = |word| strip_keyword_suffix(rest, word).filter(|name| !name.is_empty());
    let (cascade, field) = match before("cascade") {
        Some(field) => (true, field),
        None => (false, before("restrict").unwrap_or(rest)),
    };
    let field = parse_column_reference(field.trim())?;
    if field.is_empty() {
        return Err(SqlError::new("DROP COLUMN requires a column name".into()));
    }
    Ok(AlterTableOperation::DropColumn {
        field,
        cascade,
        if_exists,
    })
}

/// `raw` is what follows `RENAME [COLUMN]`.
fn parse_rename_column(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let (from, after_from) = take_leading_name(raw.trim());
    let from = parse_rename_column_operand(from)?;
    let rest = after_from.trim_start();
    let target = pattern_end(rest, 0, "to")
        .map(|end| &rest[end..])
        .filter(|target| target.starts_with(char::is_whitespace) || target.starts_with('"'))
        .ok_or_else(|| SqlError::syntax("RENAME COLUMN requires TO clause".into()))?;
    let (to, trailing) = take_leading_name(target.trim());
    if !trailing.is_empty() {
        return Err(SqlError::syntax(
            "RENAME COLUMN supports only one target column".into(),
        ));
    }
    let to = parse_rename_column_operand(to)?;
    Ok(AlterTableOperation::RenameColumn {
        from: from.field_lookup_key(),
        to: to.declared_name(),
    })
}

/// `raw` is what follows `RENAME TO`.
fn parse_rename_table(raw: &str) -> Result<AlterTableOperation, SqlError> {
    if raw.is_empty() {
        return Err(SqlError::new("RENAME TO requires a collection name".into()));
    }
    Ok(AlterTableOperation::RenameTo {
        table: parse_relation_path(raw)?.into_string(),
    })
}

fn parse_set_schema(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let schema = raw["set schema".len()..].trim();
    let path = parse_relation_path(schema)?;
    if path.components().len() != 1 {
        return Err(SqlError::new("SET SCHEMA requires one schema name".into()));
    }
    Ok(AlterTableOperation::SetSchema {
        schema: path.into_string(),
    })
}
