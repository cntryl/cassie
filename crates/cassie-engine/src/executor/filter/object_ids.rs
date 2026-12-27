//! Casts into and out of `oid` and the `reg*` types.
use super::{CassieSession, DataType, QueryError, ScalarValue, Value};
use crate::catalog::object_identity::ObjectScope;
use crate::types::object_id::{oid_from_integer, parse_oid_text, ObjectIdentifierError};
use crate::types::ObjectIdKind;

pub(super) enum CatalogCast {
    Resolve(ObjectIdKind),
    Render(ObjectIdKind),
}

pub(super) fn catalog_cast_kind(
    target: &DataType,
    source: Option<&DataType>,
) -> Option<CatalogCast> {
    match (target, source) {
        (DataType::ObjectId(kind), _) if kind.is_alias() => Some(CatalogCast::Resolve(*kind)),
        (
            DataType::Text | DataType::Name | DataType::Varchar { .. } | DataType::Char { .. },
            Some(DataType::ObjectId(kind)),
        ) if kind.is_alias() => Some(CatalogCast::Render(*kind)),
        _ => None,
    }
}

/// Casts that need the catalog: text input to a `reg*` alias resolves a name,
/// and a `reg*` value cast to text renders one. Other casts return `None`.
pub(super) fn catalog_cast(
    value: &ScalarValue,
    target: &DataType,
    source: Option<&DataType>,
    session: Option<&CassieSession>,
) -> Result<Option<ScalarValue>, QueryError> {
    match (value, catalog_cast_kind(target, source)) {
        (ScalarValue::Str(text), Some(CatalogCast::Resolve(kind))) => {
            let oid = with_scope(session, |scope| scope.resolve_required(kind, text))?;
            Ok(Some(ScalarValue::Int(i64::from(oid))))
        }
        (ScalarValue::Int(oid), Some(CatalogCast::Render(kind))) => {
            let oid = u32::try_from(*oid).map_err(|_| {
                QueryError::Cassie(ObjectIdentifierError::OutOfRange(oid.to_string()).into())
            })?;
            let label = with_scope(session, |scope| Ok(scope.label(kind, oid)))?;
            Ok(Some(ScalarValue::Str(if *target == DataType::Name {
                crate::types::name::parse_text(&label)
            } else {
                label
            })))
        }
        _ => Ok(None),
    }
}

/// Runs `lookup` in the session's catalog scope.
pub(super) fn with_scope<T>(
    session: Option<&CassieSession>,
    lookup: impl FnOnce(&ObjectScope<'_>) -> Result<T, ObjectIdentifierError>,
) -> Result<T, QueryError> {
    let (catalog, context) = session
        .and_then(CassieSession::object_identifier_lookup_context)
        .ok_or_else(|| {
            QueryError::General("object identifier lookup requires a session catalog".to_string())
        })?;
    let unusable = session.map(CassieSession::object_identifier_unusable_schemas);
    let scope = ObjectScope::new(&catalog, context.lookup_scope())
        .with_unusable_schemas(unusable.unwrap_or_default());
    lookup(&scope).map_err(|error| QueryError::Cassie(error.into()))
}

/// `to_regclass` and its siblings: nullable lookups for missing objects.
/// `to_regtype` preserves SQL type-name syntax errors; other resolver errors
/// retain the existing NULL behavior.
pub(crate) fn evaluate_lookup(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Option<Result<Value, QueryError>> {
    if matches!(name, "pg_get_userbyid" | "pg_catalog.pg_get_userbyid") {
        return Some(user_by_oid(name, args, session));
    }
    match name.strip_prefix("pg_catalog.").unwrap_or(name) {
        "pg_get_statisticsobjdef_columns" | "pg_conversion_is_visible" => {
            // No extended statistics and no conversions are stored. Check the
            // oid input all the same.
            return Some(oid_argument(name, args).map(|_| Value::Null));
        }
        "pg_tablespace_location" => {
            // The two tablespaces of the catalog have no directory of their own.
            return Some(oid_argument(name, args).map(|oid| match oid {
                Some(1663 | 1664) => Value::String(String::new()),
                _ => Value::Null,
            }));
        }
        function => {
            if let Some(property) = ObjectProperty::of_function(function) {
                return Some(object_property(property, (name, args), session));
            }
        }
    }
    let kind = crate::sql::functions::object_lookup_kind(name)?;
    Some(lookup(kind, args.first(), session))
}

/// Resolve actual catalog roles instead of manufacturing the bootstrap name.
fn user_by_oid(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    let Some(oid) = oid_argument(name, args)? else {
        return Ok(Value::Null);
    };
    let role = with_scope(session, |scope| Ok(scope.role_name(oid)))?;
    Ok(Value::String(
        role.unwrap_or_else(|| format!("unknown (OID={oid})")),
    ))
}

fn oid_argument(name: &str, args: &[Value]) -> Result<Option<u32>, QueryError> {
    let [value] = args else {
        return Err(QueryError::General(format!("{name} requires 1 arg")));
    };
    oid_value(name, value)
}

pub(super) fn oid_value(name: &str, value: &Value) -> Result<Option<u32>, QueryError> {
    let oid = match value {
        Value::Null => return Ok(None),
        Value::Int64(value) => oid_from_integer(*value).map_err(|rejected| {
            QueryError::Cassie(ObjectIdentifierError::OutOfRange(rejected.to_string()).into())
        })?,
        Value::String(text) => {
            parse_oid_text(text).map_err(|error| QueryError::Cassie(error.into()))?
        }
        _ => {
            return Err(QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "42883",
                    format!("function {name} does not exist for this input type"),
                )
                .into(),
            ));
        }
    };
    Ok(Some(oid))
}

/// The relation that an OID or a name identifies.
pub(super) fn relation_argument(
    name: &str,
    argument: &Value,
    session: Option<&CassieSession>,
) -> Result<Option<u32>, QueryError> {
    if let Value::String(text) = argument {
        return with_scope(session, |scope| {
            scope.resolve_required(ObjectIdKind::RegClass, text)
        })
        .map(Some);
    }
    oid_argument(name, std::slice::from_ref(argument))
}

pub(super) fn relation_exists(oid: u32, session: &CassieSession) -> Result<bool, QueryError> {
    with_scope(Some(session), |scope| {
        Ok(scope.relation_is_visible(oid).is_some())
    })
}

/// What a catalog function tells about one object.
#[derive(Clone, Copy)]
enum ObjectProperty {
    Publishable,
    RelationVisible,
    TypeVisible,
    RoutineVisible,
}

impl ObjectProperty {
    fn of_function(name: &str) -> Option<Self> {
        Some(match name {
            "pg_relation_is_publishable" => Self::Publishable,
            "pg_table_is_visible" => Self::RelationVisible,
            "pg_type_is_visible" => Self::TypeVisible,
            "pg_function_is_visible" => Self::RoutineVisible,
            _ => return None,
        })
    }

    const fn kind(self) -> ObjectIdKind {
        match self {
            Self::Publishable | Self::RelationVisible => ObjectIdKind::RegClass,
            Self::TypeVisible => ObjectIdKind::RegType,
            Self::RoutineVisible => ObjectIdKind::RegProc,
        }
    }

    fn read(self, scope: &ObjectScope<'_>, oid: u32) -> Option<bool> {
        match self {
            Self::Publishable => scope.relation_is_publishable(oid),
            Self::RelationVisible => scope.relation_is_visible(oid),
            Self::TypeVisible => scope.type_is_visible(oid),
            Self::RoutineVisible => scope.routine_is_visible(oid),
        }
    }
}

/// The property of the object that an OID or a name identifies; NULL for an OID
/// that identifies none.
fn object_property(
    property: ObjectProperty,
    (name, args): (&str, &[Value]),
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    let oid = if let [Value::String(text)] = args {
        with_scope(session, |scope| {
            scope.resolve_required(property.kind(), text)
        })?
    } else {
        let Some(oid) = oid_argument(name, args)? else {
            return Ok(Value::Null);
        };
        oid
    };
    with_scope(session, |scope| {
        Ok(property.read(scope, oid).map_or(Value::Null, Value::Bool))
    })
}

fn lookup(
    kind: ObjectIdKind,
    argument: Option<&Value>,
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    let Some(Value::String(text)) = argument else {
        return Ok(Value::Null);
    };
    let resolved = with_scope(session, |scope| match scope.resolve(kind, text) {
        Ok(oid) => Ok(oid),
        // PostgreSQL raises these even from the nullable lookups: a name with
        // too many dotted parts (`42601`) and a cross-database name (`0A000`).
        Err(error)
            if kind == ObjectIdKind::RegType
                || matches!(
                    error,
                    ObjectIdentifierError::PermissionDenied { .. }
                        | ObjectIdentifierError::ImproperQualifiedName(_)
                        | ObjectIdentifierError::CrossDatabase(_)
                ) =>
        {
            Err(error)
        }
        Err(_) => Ok(None),
    })?;
    Ok(resolved.map_or(Value::Null, |oid| Value::Int64(i64::from(oid))))
}

/// Integer and numeric-text input share `oidin`'s range rules. Name input
/// for the `reg*` aliases is resolved before this point.
pub(super) fn cast(value: &ScalarValue) -> Result<ScalarValue, QueryError> {
    let oid = match value {
        ScalarValue::Int(value) => oid_from_integer(*value).map_err(|rejected| {
            QueryError::Cassie(ObjectIdentifierError::OutOfRange(rejected.to_string()).into())
        })?,
        ScalarValue::Str(text) => {
            parse_oid_text(text).map_err(|error| QueryError::Cassie(error.into()))?
        }
        ScalarValue::Float(_)
        | ScalarValue::Bool(_)
        | ScalarValue::Json(_)
        | ScalarValue::Typed(_)
        | ScalarValue::Array(_) => {
            return Err(QueryError::General("cannot cast value to oid".to_string()));
        }
        ScalarValue::Null => return Ok(ScalarValue::Null),
    };
    Ok(ScalarValue::Int(i64::from(oid)))
}
