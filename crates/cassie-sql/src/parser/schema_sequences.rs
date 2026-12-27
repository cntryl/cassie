use super::schema_fields::apply_default_constraint;
use super::schema_identifiers::{parse_column_reference, parse_identifier, parse_relation_path};
use super::sequence_options::{parse_sequence_clauses, SequenceClauseRules};
use super::{
    parse_if_exists, parse_if_not_exists, split_first_token, AlterSequenceStatement,
    AlterTableOperation, CreateSequenceStatement, DataType, DropSequenceStatement, Expr,
    FieldConstraint, ParsedStatement, QueryStatement, SqlError,
};
use cassie_core::catalog::declarations::{SequenceOptions, SequencePersistence};

pub(super) fn parse_alter_column_operation(raw: &str) -> Result<AlterTableOperation, SqlError> {
    let (field, action) = super::take_leading_name(raw.trim());
    if field.is_empty() {
        return Err(SqlError::new("ALTER COLUMN requires a column name".into()));
    }
    let field = parse_column_reference(field)?;
    let action = action.trim();
    let lower = action.to_ascii_lowercase();

    let type_clause = lower
        .strip_prefix("set data type ")
        .map(|_| "set data type ".len())
        .or_else(|| lower.strip_prefix("type ").map(|_| "type ".len()));
    if let Some(type_offset) = type_clause {
        let clause = action[type_offset..].trim();
        let using_offset = super::find_top_level_keyword(clause, 0, "using");
        let type_text = using_offset
            .map_or(clause, |offset| &clause[..offset])
            .trim();
        let data_type = crate::parser::domain_scope::parse_declared_data_type(type_text)?;
        // Without USING the column's own value is converted.
        let using = match using_offset {
            None => Expr::Column(field.clone()),
            Some(offset) => {
                let expression = clause[offset + "using".len()..].trim();
                if expression.is_empty() {
                    return Err(SqlError::new("USING requires an expression".into()));
                }
                super::super::expr::parse_expression(expression)?
            }
        };
        return Ok(AlterTableOperation::AlterColumnType {
            field,
            data_type,
            using,
        });
    }

    if lower.starts_with("set default") {
        let default = action["set default".len()..].trim();
        if default.is_empty() {
            return Err(SqlError::new("SET DEFAULT requires a value".into()));
        }
        let mut constraint = FieldConstraint::new(field.clone());
        apply_default_constraint(&mut constraint, default)?;
        return Ok(AlterTableOperation::AlterColumnSetDefault {
            field,
            default_value: constraint.default_value,
            default_expression: constraint.default_expression,
            default_sequence: constraint.default_sequence,
        });
    }
    if lower == "drop default" {
        return Ok(AlterTableOperation::AlterColumnDropDefault { field });
    }
    if let Some(action) = parse_identity_alteration(action, &lower)? {
        return Ok(AlterTableOperation::AlterColumnIdentity { field, action });
    }
    if lower == "set not null" {
        return Ok(AlterTableOperation::AlterColumnSetNotNull { field });
    }
    if let Some(setting) = parse_column_storage_setting(&lower, action)? {
        return Ok(AlterTableOperation::AlterColumnStorage { field, setting });
    }
    if lower == "drop not null" {
        return Ok(AlterTableOperation::AlterColumnDropNotNull { field });
    }

    Err(SqlError::new("unsupported ALTER COLUMN operation".into()))
}

fn parse_column_storage_setting(
    lower: &str,
    action: &str,
) -> Result<Option<cassie_core::catalog::column_storage::ColumnStorageSetting>, SqlError> {
    use crate::catalog::{ColumnCompression, ColumnStorage, ColumnStorageSetting};

    let (is_storage, offset) = if lower.starts_with("set storage ") {
        (true, "set storage ".len())
    } else if lower.starts_with("set compression ") {
        (false, "set compression ".len())
    } else {
        return Ok(None);
    };
    let value = parse_identifier(action[offset..].trim())?;
    if value.is_empty() || value.contains(char::is_whitespace) {
        return Err(SqlError::syntax(
            "SET STORAGE/COMPRESSION requires one value".into(),
        ));
    }
    Ok(Some(if is_storage {
        ColumnStorageSetting::Storage(
            ColumnStorage::parse(&value).map_err(SqlError::invalid_parameter_value)?,
        )
    } else {
        ColumnStorageSetting::Compression(
            ColumnCompression::parse(&value).map_err(SqlError::invalid_parameter_value)?,
        )
    }))
}

pub(super) fn parse_create_sequence_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let after_create = trimmed["create".len()..].trim_start();
    let (persistence, after_kind) = sequence_persistence_prefix(after_create);
    let rest = after_kind
        .get("sequence".len()..)
        .ok_or_else(|| SqlError::new("CREATE SEQUENCE requires a name".into()))?
        .trim();
    let (if_not_exists, rest) = parse_if_not_exists(rest);
    let (name, trailing) = split_first_token(rest)
        .ok_or_else(|| SqlError::new("CREATE SEQUENCE requires a name".into()))?;
    let name = parse_relation_path(&name)?.into_string();
    let clauses = parse_sequence_clauses(
        trailing,
        SequenceClauseRules {
            allow_restart: false,
            allow_owned_by: true,
            allow_persistence: false,
            statement: "CREATE SEQUENCE",
        },
    )?;

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::CreateSequence(CreateSequenceStatement {
            name,
            if_not_exists,
            data_type: DataType::BigInt,
            options: clauses.options,
            owned_by: clauses.owned_by,
            persistence,
        }),
    })
}

/// `TEMP`/`TEMPORARY`/`UNLOGGED` between `CREATE` and `SEQUENCE`.
fn sequence_persistence_prefix(rest: &str) -> (SequencePersistence, &str) {
    let lower = rest.to_ascii_lowercase();
    for (prefix, persistence) in [
        ("temporary ", SequencePersistence::Temporary),
        ("temp ", SequencePersistence::Temporary),
        ("unlogged ", SequencePersistence::Unlogged),
    ] {
        if lower.starts_with(prefix) {
            return (persistence, rest[prefix.len()..].trim_start());
        }
    }
    (SequencePersistence::Permanent, rest)
}

pub(super) fn parse_alter_sequence_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed["alter sequence".len()..].trim();
    let (if_exists, rest) = parse_if_exists(rest);
    let (name, trailing) = split_first_token(rest)
        .ok_or_else(|| SqlError::new("ALTER SEQUENCE requires a name".into()))?;
    let name = parse_relation_path(&name)?;
    if let Some(operation) = super::schema_alter_table::parse_owner_confirmation(
        trailing,
        crate::ast::OwnerTarget::Sequence,
    ) {
        return Ok(ParsedStatement {
            raw_sql: trimmed.to_string(),
            statement: QueryStatement::AlterTable(crate::ast::AlterTableStatement {
                view: false,
                table: name,
                if_exists,
                operation: operation?,
            }),
        });
    }
    let name = name.into_string();
    let lower = trailing.trim_start().to_ascii_lowercase();
    if lower.starts_with("rename to ") {
        let raw = trailing.trim_start()["rename to ".len()..].trim();
        let rename_to = parse_identifier(raw)
            .map_err(|_| SqlError::new("ALTER SEQUENCE RENAME requires a name".into()))?;
        return Ok(ParsedStatement {
            raw_sql: trimmed.to_string(),
            statement: QueryStatement::AlterSequence(AlterSequenceStatement {
                name,
                if_exists,
                rename_to: Some(rename_to),
                options: SequenceOptions::default(),
                owned_by: None,
                persistence: None,
            }),
        });
    }
    let clauses = parse_sequence_clauses(
        trailing,
        SequenceClauseRules {
            allow_restart: true,
            allow_owned_by: true,
            allow_persistence: true,
            statement: "ALTER SEQUENCE",
        },
    )?;
    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::AlterSequence(AlterSequenceStatement {
            name,
            if_exists,
            rename_to: None,
            options: clauses.options,
            owned_by: clauses.owned_by,
            persistence: clauses.persistence,
        }),
    })
}

pub(super) fn parse_drop_sequence_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed["drop sequence".len()..].trim();
    let (if_exists, rest) = parse_if_exists(rest);
    let lower = rest.to_ascii_lowercase();
    let (cascade, rest) = if lower.ends_with(" cascade") {
        (true, rest[..rest.len() - " cascade".len()].trim_end())
    } else if lower.ends_with(" restrict") {
        (false, rest[..rest.len() - " restrict".len()].trim_end())
    } else {
        (false, rest)
    };
    let mut names = super::split_csv(rest)
        .iter()
        .map(|name| super::schema_identifiers::parse_relation_name(name))
        .collect::<Result<Vec<_>, _>>()?;
    if names.is_empty() || names.iter().any(String::is_empty) {
        return Err(SqlError::new("DROP SEQUENCE requires a name".into()));
    }
    let name = names.remove(0);

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::DropSequence(DropSequenceStatement {
            name,
            if_exists,
            cascade,
            additional_names: names,
        }),
    })
}

/// `ADD GENERATED ...`, `SET GENERATED ...`/`SET option`/`RESTART`, or
/// `DROP IDENTITY [IF EXISTS]`.
fn parse_identity_alteration(
    action: &str,
    lower: &str,
) -> Result<Option<crate::ast::IdentityAlteration>, SqlError> {
    use crate::ast::IdentityAlteration;
    if lower == "drop identity" || lower == "drop identity if exists" {
        return Ok(Some(IdentityAlteration::Drop {
            if_exists: lower.ends_with("if exists"),
        }));
    }
    if lower == "drop expression" || lower == "drop expression if exists" {
        return Ok(Some(IdentityAlteration::DropExpression {
            if_exists: lower.ends_with("if exists"),
        }));
    }
    if lower.starts_with("add generated") {
        let mut tokens = super::tokenize_schema_field(&action["add".len()..]).into_iter();
        tokens.next();
        let (generation, _) = super::schema_identity::parse_identity_clause(&mut tokens)?;
        let options = match tokens.next() {
            Some(token) => super::schema_identity::parse_identity_options(&token)?,
            None => cassie_core::catalog::declarations::SequenceOptions::default(),
        };
        return Ok(Some(IdentityAlteration::Add {
            generation,
            options,
        }));
    }
    let identity_option = [
        "set generated",
        "restart",
        "set increment",
        "set start",
        "set minvalue",
        "set maxvalue",
        "set no minvalue",
        "set no maxvalue",
        "set no cycle",
        "set cache",
        "set cycle",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));
    if !identity_option {
        return Ok(None);
    }
    let mut generation = None;
    let mut remaining = Vec::new();
    let mut tokens = action.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        if token.eq_ignore_ascii_case("set") {
            if tokens
                .peek()
                .is_some_and(|next| next.eq_ignore_ascii_case("generated"))
            {
                tokens.next();
                let mut rest = tokens.by_ref().map(str::to_string).peekable();
                generation = Some(super::schema_identity::parse_generation(&mut rest)?);
                remaining.extend(rest);
                break;
            }
            continue;
        }
        remaining.push(token.to_string());
    }
    let remaining = remaining
        .into_iter()
        .filter(|token| !token.eq_ignore_ascii_case("set"))
        .collect::<Vec<_>>()
        .join(" ");
    let options = super::sequence_options::parse_sequence_clauses(
        &remaining,
        super::sequence_options::SequenceClauseRules {
            allow_restart: true,
            allow_owned_by: false,
            allow_persistence: false,
            statement: "ALTER COLUMN",
        },
    )?
    .options;
    Ok(Some(IdentityAlteration::Set {
        generation,
        options,
    }))
}
