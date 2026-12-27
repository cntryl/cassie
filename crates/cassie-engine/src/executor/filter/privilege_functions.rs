use super::{text_arg, CassieSession, QueryError, Value};
use crate::catalog::object_identity::ObjectScope;
use crate::catalog::{
    local_name, normalize_role_name, relation_schema_name, Catalog, DatabaseMeta, RoleGrantTarget,
    RoleMeta, RoleObjectPrivilege, PUBLIC_ROLE_ID,
};
use crate::types::object_id::{oid_from_integer, ObjectIdentifierError, FIRST_NORMAL_OBJECT_ID};
use crate::types::ObjectIdKind;
use cassie_binder::BindingContext;
use cassie_core::catalog::quoted_legacy_role_name;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;

#[derive(Clone, Copy)]
enum ObjectKind {
    Database,
    Schema,
    Table,
}

#[derive(Clone, Copy)]
enum RequestedPrivilege {
    Connect,
    CreateSchemaObject,
    Object(RoleObjectPrivilege),
}

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    super::require_arg_count_range(name, args, 2..=3)?;
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }

    let kind = object_kind(name);
    let text = |value: &Value| {
        text_arg(name, value)?
            .ok_or_else(|| QueryError::General(format!("function '{name}' received a null input")))
    };
    let requested = parse_privileges(name, kind, &text(&args[args.len() - 1])?)?;
    let role_input = match args {
        [Value::Int64(_), _, _] => return Err(unsupported_oid(name, "role")),
        [role, _, _] => Some(text(role)?),
        _ => None,
    };
    if let Some(role) = &role_input {
        reject_oid_argument(name, "role", role)?;
    }
    let session = session
        .ok_or_else(|| QueryError::General(format!("function '{name}' requires a session")))?;
    let (catalog, context) = session.object_identifier_lookup_context().ok_or_else(|| {
        QueryError::General(format!("function '{name}' requires a session catalog"))
    })?;
    let role = match &role_input {
        Some(role) => explicit_role(&catalog, role)?,
        None => current_role(&catalog, session)?,
    };
    let current_session = role_input.is_none().then_some(session);
    let object = &args[args.len() - 2];
    if let Value::Int64(oid) = object {
        let subject = (&catalog, &context, &role, current_session);
        return privilege_by_oid(kind, subject, object_oid(*oid)?, &requested)
            .map(|allowed| allowed.map_or(Value::Null, Value::Bool));
    }
    let object_name = &text(object)?;
    // A schema can be stored under digits, so only an unknown one is an OID.
    if !matches!(kind, ObjectKind::Schema) {
        reject_oid_argument(name, "object", object_name)?;
    }

    let allowed = match kind {
        ObjectKind::Database => {
            database_privilege(&catalog, &role, object_name, &requested, current_session)?
        }
        ObjectKind::Schema => {
            schema_privilege(name, &catalog, &context, &role, object_name, &requested)?
        }
        ObjectKind::Table => table_privilege(&catalog, &context, &role, object_name, &requested)?,
    };
    Ok(Value::Bool(allowed))
}

/// Cassie grants rights to a whole relation. A table grant covers its columns.
pub(super) fn any_column(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    super::require_arg_count_range(name, args, 2..=3)?;
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let (role, relation, privilege) = match args {
        [relation, privilege] => (None, relation, privilege),
        [role, relation, privilege] => (Some(role), relation, privilege),
        _ => return Err(super::invalid_function_signature(name)),
    };
    let session = session
        .ok_or_else(|| QueryError::General(format!("function '{name}' requires a session")))?;
    let (catalog, context) = session.object_identifier_lookup_context().ok_or_else(|| {
        QueryError::General(format!("function '{name}' requires a session catalog"))
    })?;
    let scope = ObjectScope::new(&catalog, context.lookup_scope()).with_unusable_schemas(
        if matches!(relation, Value::String(_)) {
            session.object_identifier_unusable_schemas()
        } else {
            std::collections::HashSet::new()
        },
    );
    let role = column_privilege_role(&catalog, &scope, session, role)?;
    let oid = match relation {
        Value::Int64(oid) => object_oid(*oid)?,
        Value::String(relation) => resolve_object_oid(&scope, ObjectIdKind::RegClass, relation)?,
        _ => return Err(super::invalid_function_signature(name)),
    };
    let requested = column_privileges(super::text_selection::text(name, privilege)?)?;
    let Some(relation) = scope.relation_canonical_name(oid) else {
        return Ok(Value::Null);
    };
    let allowed = if role.is_admin {
        true
    } else if oid < FIRST_NORMAL_OBJECT_ID {
        let name = format!(
            "{}.{}",
            relation_schema_name(&relation),
            local_name(&relation)
        );
        // The PostgreSQL identity inventory also contains catalogs that
        // Cassie does not expose, including pg_authid.
        crate::catalog::virtual_views::schema_exists(&name)
            && requested.iter().any(|requested| {
                matches!(
                    requested,
                    RequestedPrivilege::Object(RoleObjectPrivilege::Select)
                )
            })
    } else {
        table_named_privilege(&catalog, &context, &role, &relation, &requested)
    };
    Ok(Value::Bool(allowed))
}

fn column_privilege_role(
    catalog: &Catalog,
    scope: &ObjectScope<'_>,
    session: &CassieSession,
    input: Option<&Value>,
) -> Result<RoleMeta, QueryError> {
    let public = || {
        let mut role = RoleMeta::new("public", false, false, None);
        role.object_id = PUBLIC_ROLE_ID;
        role
    };
    match input {
        None => current_role(catalog, session),
        Some(Value::String(name)) if name == "public" => Ok(public()),
        Some(Value::String(name)) => explicit_role(catalog, name),
        Some(Value::Int64(oid)) => match scope.role_name(object_oid(*oid)?) {
            Some(role) => explicit_role(catalog, &role),
            None => Ok(public()),
        },
        _ => Err(super::invalid_function_signature(
            "has_any_column_privilege",
        )),
    }
}

fn column_privileges(input: &str) -> Result<Vec<RequestedPrivilege>, QueryError> {
    let mut granted = Vec::new();
    for privilege in input.split(',').map(str::trim) {
        let normalized = privilege.to_ascii_uppercase();
        let name = normalized
            .strip_suffix(" WITH GRANT OPTION")
            .unwrap_or(&normalized);
        let privilege_granted = match name {
            "SELECT" => Some(RoleObjectPrivilege::Select),
            "INSERT" => Some(RoleObjectPrivilege::Insert),
            "UPDATE" => Some(RoleObjectPrivilege::Update),
            // Owners have REFERENCES, but Cassie has no separate REFERENCES
            // or grant-option grants. The administrator check handles both.
            "REFERENCES" => None,
            _ => {
                return Err(QueryError::Cassie(
                    cassie_runtime::DiagnosticError::new(
                        "22023",
                        format!("unrecognized privilege type: \"{privilege}\""),
                    )
                    .into(),
                ));
            }
        };
        if let Some(privilege_granted) = privilege_granted.filter(|_| name == normalized) {
            granted.push(RequestedPrivilege::Object(privilege_granted));
        }
    }
    Ok(granted)
}

/// The privilege on the object that an OID identifies. An OID without an object
/// gives NULL, but an administrator has every privilege on a schema or a database
/// before `PostgreSQL` looks for it.
fn privilege_by_oid(
    kind: ObjectKind,
    (catalog, context, role, current_session): (
        &Catalog,
        &BindingContext,
        &RoleMeta,
        Option<&CassieSession>,
    ),
    oid: u32,
    requested: &[RequestedPrivilege],
) -> Result<Option<bool>, QueryError> {
    let scope = ObjectScope::new(catalog, context.lookup_scope());
    let is_known = |kind| oid != 0 && scope.label(kind, oid) != oid.to_string();
    Ok(match kind {
        ObjectKind::Database => match database_by_oid(catalog, oid) {
            Some(database) => Some(database_privilege(
                catalog,
                role,
                &database.name,
                requested,
                current_session,
            )?),
            None => role.is_admin.then_some(true),
        },
        ObjectKind::Schema if role.is_admin || is_known(ObjectIdKind::RegNamespace) => {
            Some(schema_oid_privilege(catalog, context, role, oid, requested))
        }
        ObjectKind::Table if is_known(ObjectIdKind::RegClass) => {
            Some(table_oid_privilege(catalog, context, role, oid, requested))
        }
        ObjectKind::Schema | ObjectKind::Table => None,
    })
}

pub(super) fn object_oid(oid: i64) -> Result<u32, QueryError> {
    oid_from_integer(oid).map_err(|rejected| {
        QueryError::Cassie(ObjectIdentifierError::OutOfRange(rejected.to_string()).into())
    })
}

pub(super) fn database_by_oid(catalog: &Catalog, oid: u32) -> Option<DatabaseMeta> {
    catalog.list_databases().into_iter().find(|database| {
        cassie_catalog::virtual_views::pg::database_oid(&database.name) == i64::from(oid)
    })
}

fn object_kind(name: &str) -> ObjectKind {
    match name.strip_prefix("pg_catalog.").unwrap_or(name) {
        "has_database_privilege" => ObjectKind::Database,
        "has_schema_privilege" => ObjectKind::Schema,
        _ => ObjectKind::Table,
    }
}

fn reject_oid_argument(name: &str, argument: &str, input: &str) -> Result<(), QueryError> {
    let trimmed = input.trim();
    if trimmed == "-"
        || trimmed
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
    {
        return Err(unsupported_oid(name, argument));
    }
    Ok(())
}

fn unsupported_oid(name: &str, argument: &str) -> QueryError {
    QueryError::Cassie(CassieError::Unsupported(format!(
        "{name} does not support {argument} OID arguments"
    )))
}

fn parse_privileges(
    name: &str,
    kind: ObjectKind,
    input: &str,
) -> Result<Vec<RequestedPrivilege>, QueryError> {
    input
        .split(',')
        .map(str::trim)
        .map(|privilege| {
            let selected = match (kind, privilege.to_ascii_uppercase().as_str()) {
                (ObjectKind::Database, "CONNECT") => Some(RequestedPrivilege::Connect),
                (ObjectKind::Schema, "CREATE") => Some(RequestedPrivilege::CreateSchemaObject),
                (ObjectKind::Schema, "USAGE") => {
                    Some(RequestedPrivilege::Object(RoleObjectPrivilege::Usage))
                }
                (ObjectKind::Table, "SELECT") => {
                    Some(RequestedPrivilege::Object(RoleObjectPrivilege::Select))
                }
                (ObjectKind::Table, "INSERT") => {
                    Some(RequestedPrivilege::Object(RoleObjectPrivilege::Insert))
                }
                (ObjectKind::Table, "UPDATE") => {
                    Some(RequestedPrivilege::Object(RoleObjectPrivilege::Update))
                }
                (ObjectKind::Table, "DELETE") => {
                    Some(RequestedPrivilege::Object(RoleObjectPrivilege::Delete))
                }
                _ => None,
            };
            selected.ok_or_else(|| {
                QueryError::Cassie(CassieError::Unsupported(format!(
                    "{name} does not support privilege '{privilege}'"
                )))
            })
        })
        .collect()
}

fn explicit_role(catalog: &Catalog, name: &str) -> Result<RoleMeta, QueryError> {
    let normalized = normalize_role_name(name);
    let stored = catalog
        .get_role(&normalized)
        .or_else(|| catalog.get_role(&quoted_legacy_role_name(&normalized)));
    stored.ok_or_else(|| {
        QueryError::Cassie(CassieError::CatalogObjectNotFound {
            kind: CatalogObjectKind::Role,
            name: normalized,
        })
    })
}

fn current_role(catalog: &Catalog, session: &CassieSession) -> Result<RoleMeta, QueryError> {
    if !session.is_network_authenticated() {
        return Ok(RoleMeta::bootstrap_admin("root", None));
    }
    session
        .catalog_role(catalog)
        .or_else(|| {
            (!session.uses_aws_iam() && session.user == "root")
                .then(|| RoleMeta::bootstrap_admin("root", None))
        })
        .ok_or_else(|| {
            QueryError::Cassie(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Role,
                name: session.user.clone(),
            })
        })
}

fn database_privilege(
    catalog: &Catalog,
    role: &RoleMeta,
    name: &str,
    requested: &[RequestedPrivilege],
    current_session: Option<&CassieSession>,
) -> Result<bool, QueryError> {
    let external_access =
        current_session.and_then(|session| session.external_database_access(name));
    let database = database_named(catalog, name)?;
    Ok(requested
        .iter()
        .any(|privilege| matches!(*privilege, RequestedPrivilege::Connect))
        && external_access.unwrap_or_else(|| role.can_access_database(&database.name)))
}

pub(super) fn database_named(catalog: &Catalog, name: &str) -> Result<DatabaseMeta, QueryError> {
    catalog
        .get_database(name)
        .ok_or_else(|| unknown_database(name))
}

fn unknown_database(name: &str) -> QueryError {
    QueryError::Cassie(CassieError::CatalogObjectNotFound {
        kind: CatalogObjectKind::Database,
        name: name.to_owned(),
    })
}

/// Whether the role of `session` has CONNECT on `database`.
pub(super) fn can_connect(
    catalog: &Catalog,
    session: &CassieSession,
    database: &str,
) -> Result<bool, QueryError> {
    let role = current_role(catalog, session)?;
    let requested = [RequestedPrivilege::Connect];
    database_privilege(catalog, &role, database, &requested, Some(session))
}

fn schema_privilege(
    function: &str,
    catalog: &Catalog,
    context: &BindingContext,
    role: &RoleMeta,
    schema: &str,
    requested: &[RequestedPrivilege],
) -> Result<bool, QueryError> {
    let scope = ObjectScope::new(catalog, context.lookup_scope());
    // As in PostgreSQL, the text is the schema's name, not an identifier.
    let Some(oid) = scope.exact_namespace_oid(schema) else {
        reject_oid_argument(function, "object", schema)?;
        return Err(undefined(ObjectIdKind::RegNamespace, schema));
    };
    Ok(schema_oid_privilege(catalog, context, role, oid, requested))
}

fn schema_oid_privilege(
    catalog: &Catalog,
    context: &BindingContext,
    role: &RoleMeta,
    oid: u32,
    requested: &[RequestedPrivilege],
) -> bool {
    if role.is_admin {
        return true;
    }
    let scope = ObjectScope::new(catalog, context.lookup_scope());
    if crate::catalog::is_system_schema(&scope.label(ObjectIdKind::RegNamespace, oid)) {
        return requested.iter().any(|privilege| {
            matches!(
                privilege,
                RequestedPrivilege::Object(RoleObjectPrivilege::Usage)
            )
        });
    }
    let Some(namespace) = catalog.list_namespaces().into_iter().find(|namespace| {
        crate::catalog::object_identity::stored_namespace_oid(catalog, &namespace.name) == Some(oid)
    }) else {
        return false;
    };
    let Some(database) = catalog.get_database(&context.database) else {
        return false;
    };
    let target = RoleGrantTarget::Schema(namespace.object_id);
    holds_requested(catalog, &database.physical_family, role, &target, requested)
}

fn table_privilege(
    catalog: &Catalog,
    context: &BindingContext,
    role: &RoleMeta,
    name: &str,
    requested: &[RequestedPrivilege],
) -> Result<bool, QueryError> {
    let scope = ObjectScope::new(catalog, context.lookup_scope());
    let oid = resolve_object_oid(&scope, ObjectIdKind::RegClass, name)?;
    Ok(table_oid_privilege(catalog, context, role, oid, requested))
}

fn table_oid_privilege(
    catalog: &Catalog,
    context: &BindingContext,
    role: &RoleMeta,
    oid: u32,
    requested: &[RequestedPrivilege],
) -> bool {
    if role.is_admin || oid < FIRST_NORMAL_OBJECT_ID {
        return true;
    }
    let Some(relation) =
        ObjectScope::new(catalog, context.lookup_scope()).relation_canonical_name(oid)
    else {
        return false;
    };
    table_named_privilege(catalog, context, role, &relation, requested)
}

fn table_named_privilege(
    catalog: &Catalog,
    context: &BindingContext,
    role: &RoleMeta,
    relation: &str,
    requested: &[RequestedPrivilege],
) -> bool {
    let Some(target) = catalog.relation_grant_target(relation) else {
        return false;
    };
    let Some(database) = catalog.get_database(&context.database) else {
        return false;
    };
    holds_requested(catalog, &database.physical_family, role, &target, requested)
}

fn holds_requested(
    catalog: &Catalog,
    database_family: &str,
    role: &RoleMeta,
    target: &RoleGrantTarget,
    requested: &[RequestedPrivilege],
) -> bool {
    requested.iter().any(|requested| {
        matches!(requested, RequestedPrivilege::Object(privilege)
            if catalog.role_holds(database_family, role.object_id, target, *privilege))
    })
}

fn resolve_object_oid(
    scope: &ObjectScope<'_>,
    kind: ObjectIdKind,
    name: &str,
) -> Result<u32, QueryError> {
    let oid = scope
        .resolve_required(kind, name)
        .map_err(|error| QueryError::Cassie(error.into()))?;
    let label = scope.label(kind, oid);
    if oid == 0 || label == oid.to_string() {
        return Err(undefined(kind, name.trim()));
    }
    Ok(oid)
}

fn undefined(kind: ObjectIdKind, name: &str) -> QueryError {
    QueryError::Cassie(
        crate::types::ObjectIdentifierError::Undefined {
            kind,
            name: name.to_owned(),
        }
        .into(),
    )
}
