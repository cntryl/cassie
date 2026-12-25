//! Identifier quoting and legacy `format_type` display policy.

pub(in crate::executor::filter) fn quote_identifier(value: &str) -> String {
    if !identifier_is_unquoted(value) {
        return format!("\"{}\"", value.replace('"', "\"\""));
    }
    value.to_string()
}

pub(in crate::executor::filter) fn identifier_is_unquoted(value: &str) -> bool {
    let simple = value
        .chars()
        .next()
        .is_some_and(|ch| ch == '_' || ch.is_ascii_lowercase())
        && value
            .chars()
            .all(|ch| ch == '_' || ch.is_ascii_lowercase() || ch.is_ascii_digit());
    simple && !is_reserved_identifier(value)
}

fn is_reserved_identifier(value: &str) -> bool {
    const POSTGRES_RESERVED_IDENTIFIERS: &[&str] = &[
        "all",
        "analyse",
        "analyze",
        "and",
        "any",
        "array",
        "as",
        "asc",
        "asymmetric",
        "both",
        "case",
        "cast",
        "check",
        "collate",
        "column",
        "constraint",
        "create",
        "current_catalog",
        "current_date",
        "current_role",
        "current_time",
        "current_timestamp",
        "current_user",
        "default",
        "deferrable",
        "desc",
        "distinct",
        "do",
        "else",
        "end",
        "except",
        "false",
        "fetch",
        "for",
        "foreign",
        "from",
        "grant",
        "group",
        "having",
        "in",
        "initially",
        "intersect",
        "into",
        "lateral",
        "leading",
        "limit",
        "localtime",
        "localtimestamp",
        "not",
        "null",
        "offset",
        "on",
        "only",
        "or",
        "order",
        "placing",
        "primary",
        "references",
        "returning",
        "select",
        "session_user",
        "some",
        "symmetric",
        "system_user",
        "table",
        "then",
        "to",
        "trailing",
        "true",
        "union",
        "unique",
        "user",
        "using",
        "variadic",
        "when",
        "where",
        "window",
        "with",
    ];
    POSTGRES_RESERVED_IDENTIFIERS.binary_search(&value).is_ok()
}

/// `format_type` for a user-defined type: a domain, an enum, a composite type
/// or a table's row type (and their array types) prints its name,
/// schema-qualified when the search path does not reach it, as `regtype`
/// output does. `None` for an OID that names no user type.
pub(super) fn format_user_type_oid(
    oid: i64,
    session: Option<&crate::app::CassieSession>,
) -> Option<String> {
    use crate::catalog::object_identity::ObjectScope;
    use crate::types::ObjectIdKind;

    let oid = u32::try_from(oid).ok().filter(|oid| *oid >= 16_384)?;
    let (catalog, context) = session.and_then(crate::app::CassieSession::object_lookup_context)?;
    let label =
        ObjectScope::new(&catalog, context.lookup_scope()).label(ObjectIdKind::RegType, oid);
    // An unknown OID renders as its number.
    (label != oid.to_string()).then_some(label)
}

pub(super) fn format_type_oid(oid: i64, typmod: i64) -> String {
    match oid {
        16 => "boolean".to_string(),
        17 => "bytea".to_string(),
        20 => "bigint".to_string(),
        21 => "smallint".to_string(),
        23 => "integer".to_string(),
        25 => "text".to_string(),
        114 => "json".to_string(),
        701 => "double precision".to_string(),
        700 => "real".to_string(),
        1142 => "timestamp without time zone".to_string(),
        1042 if typmod < 4 => "bpchar".to_string(),
        1042 => format_character_type("character", typmod),
        1043 => format_character_type("character varying", typmod),
        1560 => format_bit_type("bit", typmod),
        1562 => format_bit_type("bit varying", typmod),
        1082 => "date".to_string(),
        1083 => "time without time zone".to_string(),
        1114 => format_temporal_type("timestamp", typmod, " without time zone"),
        1184 => format_temporal_type("timestamp", typmod, " with time zone"),
        1186 => "interval".to_string(),
        1266 => "time with time zone".to_string(),
        869 => "inet".to_string(),
        19 => "name".to_string(),
        26 => "oid".to_string(),
        1007 => "integer[]".to_string(),
        1009 => "text[]".to_string(),
        1231 => "numeric[]".to_string(),
        1700 => format_numeric_type(typmod),
        3802 => "jsonb".to_string(),
        2950 => "uuid".to_string(),
        oid if (34_000..50_000).contains(&oid) => "array".to_string(),
        _ => oid.to_string(),
    }

    fn format_numeric_type(typmod: i64) -> String {
        if typmod < 4 {
            return "numeric".to_owned();
        }
        let encoded = typmod - 4;
        let precision = (encoded >> 16) & 0xffff;
        let scale = encoded & 0xffff;
        format!("numeric({precision},{scale})")
    }

    fn format_temporal_type(name: &str, typmod: i64, suffix: &str) -> String {
        if (0..=6).contains(&typmod) {
            format!("{name}({typmod}){suffix}")
        } else {
            format!("{name}{suffix}")
        }
    }

    fn format_bit_type(name: &str, typmod: i64) -> String {
        if typmod >= 0 {
            format!("{name}({typmod})")
        } else if name == "bit" {
            "\"bit\"".to_owned()
        } else {
            name.to_owned()
        }
    }
}

fn format_character_type(name: &str, typmod: i64) -> String {
    if typmod >= 4 {
        format!("{name}({})", typmod - 4)
    } else {
        name.to_string()
    }
}
