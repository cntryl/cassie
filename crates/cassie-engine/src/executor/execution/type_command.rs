//! `CREATE TYPE ... AS (...)`, `DROP TYPE` and the `ALTER TYPE` dispatch (#828).

use super::command_output::empty as empty_command;
use super::domain_command::{ensure_droppable, remove_domain};
use super::{Cassie, CassieSession, QueryError};
use crate::catalog::{
    canonical_relation_name, canonical_schema_name, is_system_schema, parse_name,
    CompositeTypeMeta, ParsedName, COMPOSITE_TYPE_FORMAT_VERSION, DEFAULT_SCHEMA,
};
use crate::sql::ast::{TypeAction, TypeAttribute, TypeStatement};
use crate::types::CompositeField;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::DiagnosticError;
use cassie_runtime::QueryResult;

pub(super) const ROOT_OID: u32 = 10;
/// First revision of a newly created composite descriptor.
const INITIAL_REVISION: u64 = 1;

pub(super) fn execute(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &TypeStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let database = session
        .and_then(CassieSession::current_database)
        .unwrap_or(&cassie.default_database)
        .to_owned();
    let context = cassie.binding_context_for_session(session);
    match &statement.action {
        TypeAction::Create { name, attributes } => create(
            cassie,
            &database,
            context.current_schema(),
            name,
            attributes,
            controls,
        ),
        TypeAction::CreateEnum { name, labels } => super::enum_command::create(
            cassie,
            &database,
            context.current_schema(),
            name,
            labels,
            controls,
        ),
        TypeAction::Alter { name, alteration } => super::type_alter::alter(
            cassie,
            &super::type_alter::AlterScope {
                session,
                database: &database,
                search_order: &context.relation_search_order(),
            },
            name,
            alteration,
            controls,
        ),
        TypeAction::Domain(action) => {
            super::domain_command::execute(cassie, session, action, controls)
        }
        TypeAction::Drop {
            names,
            if_exists,
            cascade,
        } => drop_types(
            cassie,
            &database,
            &context.relation_search_order(),
            names,
            *if_exists,
            *cascade,
            controls,
        ),
    }
}

pub(super) fn diagnostic(state: &'static str, message: String) -> QueryError {
    CassieError::from(DiagnosticError::new(state, message)).into()
}

/// Splits a requested type name into its schema and unqualified name.
pub(super) fn creation_target(
    database: &str,
    current_schema: &str,
    raw: &str,
) -> Result<(String, String), QueryError> {
    match parse_name(raw).map_err(|message| diagnostic("42602", message))? {
        ParsedName::Unqualified(name) => Ok((current_schema.to_owned(), name)),
        ParsedName::SchemaQualified { schema, name } => Ok((schema, name)),
        ParsedName::DatabaseQualified {
            database: named,
            schema,
            name,
        } => {
            if named.eq_ignore_ascii_case(database) {
                Ok((schema, name))
            } else {
                Err(diagnostic(
                    "0A000",
                    "cross-database type references are not implemented".into(),
                ))
            }
        }
    }
}

fn create(
    cassie: &Cassie,
    database: &str,
    current_schema: &str,
    raw_name: &str,
    attributes: &[TypeAttribute],
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let (schema, name) = creation_target(database, current_schema, raw_name)?;
    if is_system_schema(&schema) {
        return Err(diagnostic(
            "42501",
            format!("permission denied to create type in schema \"{schema}\""),
        ));
    }
    if cassie.catalog.is_reserved_graph_schema(database, &schema) {
        return Err(crate::catalog::graph_schema::reserved_schema_error("create a type").into());
    }
    let canonical_schema = canonical_schema_name(database, &schema);
    if !(schema.eq_ignore_ascii_case(DEFAULT_SCHEMA)
        || cassie.catalog.namespace_exists(&canonical_schema))
    {
        return Err(diagnostic(
            "3F000",
            format!("schema \"{schema}\" does not exist"),
        ));
    }
    let canonical = canonical_relation_name(database, &schema, &name);
    if relation_name_occupied(cassie, database, &canonical, controls)? {
        return Err(diagnostic(
            "42710",
            format!("type \"{name}\" already exists"),
        ));
    }
    let fields = validated_fields(attributes)?;
    let output = empty_command("CREATE TYPE", controls)?;
    let allocate = || cassie.midge.allocate_object_id().map_err(QueryError::from);
    let metadata = CompositeTypeMeta {
        format_version: COMPOSITE_TYPE_FORMAT_VERSION,
        database: database.to_owned(),
        name: canonical,
        object_id: allocate()?,
        array_object_id: allocate()?,
        relation_object_id: allocate()?,
        owner_oid: ROOT_OID,
        revision: INITIAL_REVISION,
        fields,
        dropped_positions: Vec::new(),
    };
    cassie
        .midge
        .put_composite_type(&metadata)
        .map_err(QueryError::from)?;
    cassie.catalog.register_composite_type(metadata);
    Ok(output)
}

/// A composite type owns a `pg_class` row, so it shares the relation namespace
/// with tables, views, sequences and indexes.
pub(super) fn relation_name_occupied(
    cassie: &Cassie,
    database: &str,
    canonical: &str,
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    Ok(cassie.catalog.composite_type_exists(canonical)
        || cassie.catalog.domain_type_exists(canonical)
        || cassie.catalog.enum_type_exists(canonical)
        || cassie.catalog.get_schema(canonical).is_some()
        || cassie.catalog.relation_exists(canonical)
        || cassie.catalog.sequence_exists(canonical)
        || cassie.catalog.index_relation_name_occupied(
            canonical,
            database,
            false,
            Some(controls),
        )?)
}

/// The error for renaming a composite type onto an occupied name: PostgreSQL
/// reports a domain as a type collision (`42710`) and anything else as a
/// relation collision (`42P07`).
pub(super) fn rename_collision(cassie: &Cassie, canonical: &str, new_name: &str) -> QueryError {
    if cassie.catalog.domain_type_exists(canonical) || cassie.catalog.enum_type_exists(canonical) {
        return diagnostic("42710", format!("type \"{new_name}\" already exists"));
    }
    diagnostic("42P07", format!("relation \"{new_name}\" already exists"))
}

/// The error for moving a composite type onto an occupied name: a name in the
/// type namespace (tables, views, composite types, domains) is `42710`, a
/// sequence or index that has no row type is `42P07`.
pub(super) fn set_schema_collision(
    cassie: &Cassie,
    canonical: &str,
    name: &str,
    schema: &str,
) -> QueryError {
    let in_type_namespace = cassie.catalog.composite_type_exists(canonical)
        || cassie.catalog.domain_type_exists(canonical)
        || cassie.catalog.enum_type_exists(canonical)
        || cassie.catalog.get_schema(canonical).is_some()
        || cassie.catalog.relation_exists(canonical);
    if in_type_namespace {
        return diagnostic(
            "42710",
            format!("type \"{name}\" already exists in schema \"{schema}\""),
        );
    }
    diagnostic(
        "42P07",
        format!("relation \"{name}\" already exists in schema \"{schema}\""),
    )
}

fn validated_fields(attributes: &[TypeAttribute]) -> Result<Vec<CompositeField>, QueryError> {
    let mut fields: Vec<CompositeField> = Vec::with_capacity(attributes.len());
    for attribute in attributes {
        // Names arrive folded: unquoted lower case, quoted exactly as written.
        if fields.iter().any(|field| field.name == attribute.name) {
            return Err(diagnostic(
                "42701",
                format!("column \"{}\" specified more than once", attribute.name),
            ));
        }
        fields.push(CompositeField {
            name: attribute.name.clone(),
            data_type: attribute.data_type.clone(),
        });
    }
    Ok(fields)
}

/// A table's row type lives and dies with the table (PostgreSQL `2BP01`).
fn row_type_requires_table(name: &str) -> QueryError {
    CassieError::from(
        DiagnosticError::new(
            "2BP01",
            format!("cannot drop type {name} because table {name} requires it"),
        )
        .with_hint(format!("You can drop table {name} instead.")),
    )
    .into()
}

/// The reserved `cassie_graph` types are never dropped, even by `CASCADE`.
fn forbid_reserved_drop(cassie: &Cassie, metadata: &CompositeTypeMeta) -> Result<(), QueryError> {
    if cassie
        .catalog
        .is_reserved_graph_schema(&metadata.database, &metadata.schema_name())
    {
        return Err(crate::catalog::graph_schema::reserved_schema_error("drop a type").into());
    }
    Ok(())
}

fn drop_types(
    cassie: &Cassie,
    database: &str,
    search_order: &[&str],
    names: &[String],
    if_exists: bool,
    cascade: bool,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut targets = Vec::with_capacity(names.len());
    let mut domains = Vec::new();
    let mut enums = Vec::new();
    for raw in names {
        // An enum earlier in the search path than any same-named composite or
        // domain type is the object the name denotes (#827).
        if let Some(enum_type) =
            super::enum_command::resolve_first_in_path(cassie, database, search_order, raw)
        {
            super::enum_command::ensure_droppable(cassie, &enum_type, cascade)?;
            enums.push(enum_type);
            continue;
        }
        let Some(metadata) = cassie
            .catalog
            .resolve_composite_type(database, search_order, raw)
        else {
            if let Some(domain) = cassie
                .catalog
                .resolve_domain_type(database, search_order, raw)
            {
                ensure_droppable(cassie, &domain, cascade)?;
                domains.push(domain);
                continue;
            }
            if let Some(enum_type) = cassie
                .catalog
                .resolve_enum_type(database, search_order, raw)
            {
                super::enum_command::ensure_droppable(cassie, &enum_type, cascade)?;
                enums.push(enum_type);
                continue;
            }
            if let Some(row_type) = cassie_catalog::user_types::resolve_relation_row_type(
                &cassie.catalog,
                database,
                search_order,
                raw,
            ) {
                return Err(row_type_requires_table(&row_type.name));
            }
            if if_exists {
                continue;
            }
            return Err(diagnostic(
                "42704",
                format!("type \"{raw}\" does not exist"),
            ));
        };
        forbid_reserved_drop(cassie, &metadata)?;
        let oid = metadata.type_oid();
        let dependents = cassie.catalog.composite_type_dependents(oid);
        if !dependents.is_empty() {
            if cascade {
                return Err(diagnostic(
                    "0A000",
                    format!(
                        "DROP TYPE ... CASCADE of \"{}\" with dependent objects is not supported",
                        metadata.local_name()
                    ),
                ));
            }
            return Err(CassieError::from(
                DiagnosticError::new(
                    "2BP01",
                    format!(
                        "cannot drop type {} because other objects depend on it",
                        metadata.local_name()
                    ),
                )
                .with_detail(
                    dependents
                        .iter()
                        .map(|dependent| {
                            format!("{dependent} depends on type {}", metadata.local_name())
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .with_hint("Use DROP ... CASCADE to drop the dependent objects too."),
            )
            .into());
        }
        targets.push(metadata);
    }
    let output = empty_command("DROP TYPE", controls)?;
    for metadata in targets {
        cassie
            .midge
            .delete_composite_type(database, &metadata.name)
            .map_err(QueryError::from)?;
        cassie.catalog.unregister_composite_type(&metadata.name);
    }
    for domain in &domains {
        remove_domain(cassie, database, domain)?;
    }
    for enum_type in &enums {
        super::enum_command::remove_enum(cassie, database, enum_type)?;
    }
    Ok(output)
}
