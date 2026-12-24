//! `CREATE`, `ALTER` and `DROP ROLE`, `GRANT` and `REVOKE`.

use super::{
    parse_identifier, parse_if_exists, parse_if_not_exists, parse_relation_name, take_leading_name,
    tokenize_schema_field,
};
use crate::ast::{
    AlterRoleStatement, CreateRoleStatement, DatabaseConnectPrivilegeStatement, DropRoleStatement,
    ObjectPrivilegeStatement, ObjectPrivilegeTarget, ParsedStatement, QueryStatement,
};
use crate::parser::clauses::split_top_level;
use crate::parser::expr::split_csv;
use crate::parser::{parse_optional_role_password, SqlError};
use cassie_core::catalog::declarations::RoleObjectPrivilege;

/// Reads a role name: quotes keep its spelling, an unquoted name is folded to
/// lower case.
fn parse_role_name(raw: &str) -> Result<String, SqlError> {
    if let Some(body) = raw.strip_prefix('"') {
        return match crate::identifier_text::quoted(body, crate::identifier_text::IDENTIFIER_BYTES)
        {
            Some((name, consumed)) if !name.is_empty() && consumed == body.len() => Ok(name),
            _ => Err(SqlError::new(format!("invalid role name '{raw}'"))),
        };
    }
    if raw.chars().any(char::is_whitespace) {
        return Err(SqlError::new(format!("invalid role name '{raw}'")));
    }
    Ok(raw.to_ascii_lowercase())
}

pub(in crate::parser) fn parse_create_role_statement(
    sql: &str,
    user_alias: bool,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed[11..].trim();
    let (if_not_exists, rest) = parse_if_not_exists(rest);
    let (name, options) = take_leading_name(rest);
    if name.is_empty() {
        return Err(SqlError::new("missing role name".into()));
    }
    let name = parse_role_name(name)?;
    let mut tokens = tokenize_schema_field(options.trim()).into_iter();

    let mut login = user_alias;
    let mut aws_iam_login = false;
    let mut password = None;
    while let Some(token) = tokens.next() {
        match token.to_ascii_lowercase().as_str() {
            "login" => login = true,
            "external" if !aws_iam_login => {
                if !tokens
                    .next()
                    .is_some_and(|next| next.eq_ignore_ascii_case("login"))
                {
                    return Err(SqlError::new("EXTERNAL requires LOGIN".into()));
                }
                login = true;
                aws_iam_login = true;
            }
            "nologin" => login = false,
            "password" => {
                let raw_password = tokens
                    .next()
                    .ok_or_else(|| SqlError::new("PASSWORD requires a value".into()))?;
                password = parse_optional_role_password(&raw_password)?;
            }
            other => {
                return Err(SqlError::new(format!(
                    "unsupported CREATE ROLE option '{other}'"
                )));
            }
        }
    }

    if aws_iam_login && (!login || password.is_some()) {
        return Err(SqlError::new(
            "EXTERNAL LOGIN cannot use PASSWORD or NOLOGIN".into(),
        ));
    }
    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::CreateRole(CreateRoleStatement {
            name,
            if_not_exists,
            login,
            aws_iam_login,
            password,
        }),
    })
}

pub(in crate::parser) fn parse_alter_role_statement(
    sql: &str,
    _user_alias: bool,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed[10..].trim();
    let (name, rest) = take_leading_name(rest);
    if name.is_empty() {
        return Err(SqlError::new("missing role name".into()));
    }
    let name = parse_role_name(name)?;
    let options = tokenize_schema_field(rest.trim());
    if let Some(binding) = parse_aws_iam_binding(&options)? {
        return Ok(ParsedStatement {
            raw_sql: trimmed.to_owned(),
            statement: QueryStatement::AlterRole(AlterRoleStatement {
                name,
                login: None,
                password: None,
                aws_iam_binding: Some(binding),
            }),
        });
    }
    let mut tokens = options.into_iter();
    let mut login = None;
    let mut password = None;

    while let Some(token) = tokens.next() {
        match token.to_ascii_lowercase().as_str() {
            "login" => login = Some(true),
            "nologin" => login = Some(false),
            "password" => {
                let raw_password = tokens
                    .next()
                    .ok_or_else(|| SqlError::new("PASSWORD requires a value".into()))?;
                password = parse_optional_role_password(&raw_password)?;
            }
            other => {
                return Err(SqlError::new(format!(
                    "unsupported ALTER ROLE option '{other}'"
                )));
            }
        }
    }

    if login.is_none() && password.is_none() {
        return Err(SqlError::new(
            "ALTER ROLE requires at least one option".into(),
        ));
    }

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::AlterRole(AlterRoleStatement {
            name,
            login,
            password,
            aws_iam_binding: None,
        }),
    })
}

fn parse_aws_iam_binding(
    options: &[String],
) -> Result<Option<crate::ast::AlterAwsIamBinding>, SqlError> {
    let Some(verb) = options.first() else {
        return Ok(None);
    };
    let bind = if verb.eq_ignore_ascii_case("BIND") {
        true
    } else if verb.eq_ignore_ascii_case("UNBIND") {
        false
    } else {
        return Ok(None);
    };
    let (workload, subject, uri) = match options {
        [_, aws, iam, role, subject, issuer, uri]
            if aws.eq_ignore_ascii_case("AWS")
                && iam.eq_ignore_ascii_case("IAM")
                && role.eq_ignore_ascii_case("ROLE")
                && issuer.eq_ignore_ascii_case("ISSUER") =>
        {
            (false, subject, uri)
        }
        [_, workload, identity, subject, issuer, uri]
            if workload.eq_ignore_ascii_case("WORKLOAD")
                && identity.eq_ignore_ascii_case("IDENTITY")
                && issuer.eq_ignore_ascii_case("ISSUER") =>
        {
            (true, subject, uri)
        }
        _ => return Err(SqlError::new(
            "expected BIND or UNBIND AWS IAM ROLE '<arn>' or WORKLOAD IDENTITY '<subject>', followed by ISSUER '<url>'".into(),
        )),
    };
    let unquote = |token: &str| {
        token
            .strip_prefix('\'')
            .and_then(|value| value.strip_suffix('\''))
            .filter(|value| !value.is_empty() && !value.contains('\''))
            .map(str::to_owned)
            .ok_or_else(|| {
                SqlError::new("workload identity and issuer require quoted strings".into())
            })
    };
    Ok(Some(crate::ast::AlterAwsIamBinding {
        bind,
        workload,
        role_arn: unquote(subject)?,
        issuer: unquote(uri)?,
    }))
}

pub(in crate::parser) fn parse_drop_role_statement(sql: &str) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let rest = trimmed[9..].trim();
    let (if_exists, rest) = parse_if_exists(rest);
    let role = rest.trim();
    if role.is_empty() {
        return Err(SqlError::new("missing role name".into()));
    }
    let (role, trailing) = take_leading_name(role);
    if !trailing.trim().is_empty() {
        return Err(SqlError::new(
            "DROP ROLE supports only a single role name".into(),
        ));
    }

    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: QueryStatement::DropRole(DropRoleStatement {
            name: parse_role_name(role)?,
            if_exists,
        }),
    })
}

pub(in crate::parser) fn parse_database_connect_privilege_statement(
    sql: &str,
    grant: bool,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let tokens = tokenize_schema_field(trimmed);
    let connector = if grant { "to" } else { "from" };
    let expected_verb = if grant { "grant" } else { "revoke" };
    if tokens.len() != 7
        || !tokens[0].eq_ignore_ascii_case(expected_verb)
        || !tokens[1].eq_ignore_ascii_case("connect")
        || !tokens[2].eq_ignore_ascii_case("on")
        || !tokens[3].eq_ignore_ascii_case("database")
        || !tokens[5].eq_ignore_ascii_case(connector)
    {
        return Err(SqlError::new(format!(
            "{} CONNECT supports exactly one database and one role",
            expected_verb.to_ascii_uppercase()
        )));
    }
    let statement = DatabaseConnectPrivilegeStatement {
        database: parse_identifier(&tokens[4])?,
        role: parse_role_name(&tokens[6])?,
        object: None,
    };
    if statement.database.is_empty() || statement.role.is_empty() {
        return Err(SqlError::new(format!(
            "{} CONNECT requires one database and one role",
            expected_verb.to_ascii_uppercase()
        )));
    }
    Ok(ParsedStatement {
        raw_sql: trimmed.to_string(),
        statement: if grant {
            QueryStatement::GrantDatabaseConnect(statement)
        } else {
            QueryStatement::RevokeDatabaseConnect(statement)
        },
    })
}

pub(in crate::parser) fn parse_object_privilege_statement(
    sql: &str,
    grant: bool,
) -> Result<ParsedStatement, SqlError> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let connector = if grant { "to" } else { "from" };
    let verb = if grant { "grant" } else { "revoke" };
    let raw = trimmed
        .get(verb.len()..)
        .filter(|_| {
            trimmed
                .get(..verb.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(verb))
        })
        .ok_or_else(|| SqlError::syntax(format!("expected {verb} privilege statement")))?
        .trim();
    let (privileges_raw, target_clause) = split_top_level(raw, "on").ok_or_else(|| {
        SqlError::unsupported(format!("{verb} supports only direct schema/table grants"))
    })?;
    let (target_clause, role_raw) = split_top_level(target_clause, connector)
        .ok_or_else(|| SqlError::syntax(format!("{verb} requires one role after {connector}")))?;
    let target_clause = target_clause.trim();
    let lower_target = target_clause.to_ascii_lowercase();
    let (target, target_raw, permitted) = if let Some(name) = lower_target.strip_prefix("schema ") {
        (
            ObjectPrivilegeTarget::Schema(parse_identifier(&target_clause[7..])?),
            name.trim(),
            &[RoleObjectPrivilege::Usage][..],
        )
    } else if let Some(name) = lower_target.strip_prefix("table ") {
        (
            // The name is read back as a path, so its quotes are kept.
            ObjectPrivilegeTarget::Table(parse_relation_name(&target_clause[6..])?),
            name.trim(),
            &[
                RoleObjectPrivilege::Select,
                RoleObjectPrivilege::Insert,
                RoleObjectPrivilege::Update,
                RoleObjectPrivilege::Delete,
            ][..],
        )
    } else {
        return Err(SqlError::unsupported(format!(
            "{verb} supports only schema USAGE and table SELECT/INSERT/UPDATE/DELETE grants"
        )));
    };
    if target_raw.is_empty() {
        return Err(SqlError::syntax(format!("{verb} requires a target object")));
    }
    let mut privileges = Vec::new();
    for raw_privilege in split_csv(privileges_raw) {
        let privilege = match raw_privilege.trim().to_ascii_lowercase().as_str() {
            "usage" => RoleObjectPrivilege::Usage,
            "select" => RoleObjectPrivilege::Select,
            "insert" => RoleObjectPrivilege::Insert,
            "update" => RoleObjectPrivilege::Update,
            "delete" => RoleObjectPrivilege::Delete,
            _ => {
                return Err(SqlError::unsupported(format!(
                    "unsupported direct privilege '{}'",
                    raw_privilege.trim()
                )));
            }
        };
        if !permitted.contains(&privilege) {
            return Err(SqlError::unsupported(format!(
                "privilege '{}' is not supported for this target",
                raw_privilege.trim()
            )));
        }
        if !privileges.contains(&privilege) {
            privileges.push(privilege);
        }
    }
    if privileges.is_empty() {
        return Err(SqlError::syntax(format!(
            "{verb} requires at least one privilege"
        )));
    }
    let role = parse_role_name(role_raw.trim())?;
    if role.is_empty() {
        return Err(SqlError::syntax(format!("{verb} requires one grantee")));
    }
    if role.eq_ignore_ascii_case("public") {
        return Err(SqlError::unsupported(
            "PUBLIC object grants are not supported".to_string(),
        ));
    }
    let statement = DatabaseConnectPrivilegeStatement {
        database: String::new(),
        role,
        object: Some(ObjectPrivilegeStatement { target, privileges }),
    };
    Ok(ParsedStatement {
        raw_sql: trimmed.to_owned(),
        statement: if grant {
            QueryStatement::GrantDatabaseConnect(statement)
        } else {
            QueryStatement::RevokeDatabaseConnect(statement)
        },
    })
}
