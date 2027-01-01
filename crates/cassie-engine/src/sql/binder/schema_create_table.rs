use super::{composite_foreign_keys, schema_alter_constraints, schema_checks, schema_defaults};
use super::{
    normalize_relation_name, resolve_relation_path, virtual_views, BindingContext, Catalog, HashSet,
};
use crate::sql::ast::IdentifierPath;
use crate::sql::binder::normalize_new_relation_path;
use crate::types::DataType;
use cassie_runtime::CassieError;

pub fn bind_create_table(
    mut statement: crate::sql::ast::CreateTableStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<crate::sql::ast::CreateTableStatement, CassieError> {
    let name = new_table_name(&statement, catalog, context)?;
    if name.is_empty() {
        return Err(CassieError::Planner(
            "CREATE TABLE requires a table name".into(),
        ));
    }
    if !statement.if_not_exists {
        catalog.reject_composite_relation_name(&name)?;
    }
    // A domain is not a relation, so IF NOT EXISTS cannot skip it: the table's
    // row type would collide with the domain (42710).
    catalog.reject_domain_relation_name(&name)?;
    let already_exists = catalog.relation_exists(&name)
        || virtual_views::schema(&name).is_some()
        || catalog.composite_type_exists(&name);
    if !statement.if_not_exists && already_exists {
        return Err(cassie_runtime::DiagnosticError::new(
            "42P07",
            format!("collection '{name}' already exists"),
        )
        .into());
    }
    if statement.if_not_exists && already_exists {
        statement.table = canonical_relation_path(&name)?;
        return Ok(statement);
    }

    if statement.as_query.is_some() {
        statement.table = canonical_relation_path(&name)?;
        return Ok(statement);
    }

    if matches!(
        statement.storage_mode,
        crate::catalog::CollectionStorageMode::ColumnIndexed
    ) {
        return Err(CassieError::Planner(
            "CREATE TABLE storage mode 'column_indexed' is derived and cannot be created explicitly"
                .into(),
        ));
    }

    if let Some(like) = statement.like.as_mut() {
        let source = resolve_relation_path(&like.source, catalog, context)?;
        like.source = canonical_relation_path(&source)?;
    }

    let own_constraints =
        schema_checks::bind_create_checks(&mut statement.fields, catalog, context)?;
    name_own_primary_key(&mut statement.fields, &name, &own_constraints, context)?;
    let own_unique_fields = own_unique_fields(&statement.fields, &own_constraints);
    validate_and_bind_table_fields(
        &mut statement.fields,
        &name,
        catalog,
        context,
        &own_unique_fields,
    )?;
    bind_composite_foreign_keys(
        &mut statement.fields,
        &name,
        &own_constraints,
        catalog,
        context,
    )?;

    for constraint in statement.fields.iter().flat_map(|field| &field.constraints) {
        super::temporary_references::check_key(&name, constraint)?;
    }
    requalify_serial_sequences(&mut statement, &name, catalog, context)?;
    statement.table = canonical_relation_path(&name)?;
    Ok(statement)
}

/// The stored name of a new table; a temporary one is in the session's schema.
pub(crate) fn new_table_name(
    statement: &crate::sql::ast::CreateTableStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    let written = statement
        .table
        .parsed_name()
        .map_err(CassieError::Planner)?;
    match (written, statement.temporary, &context.temporary_schema) {
        (crate::catalog::ParsedName::Unqualified(name), Some(_), Some(schema)) => Ok(
            crate::catalog::canonical_relation_name(&context.database, schema, &name),
        ),
        (_, Some(_), None) => Err(CassieError::Unsupported(
            "temporary tables need a session".to_owned(),
        )),
        _ => normalize_new_relation_path(&statement.table, context, catalog),
    }
}

/// Names the key column of each `REFERENCES` without a column list that points
/// at the table being created, which the catalog does not hold yet.
fn name_own_primary_key(
    fields: &mut [crate::sql::ast::FieldDefinition],
    table: &str,
    own_constraints: &[crate::catalog::FieldConstraint],
    context: &BindingContext,
) -> Result<(), CassieError> {
    for constraint in fields.iter_mut().flat_map(|field| &mut field.constraints) {
        // A new table has no rows that a key could skip.
        constraint.mark_foreign_key_valid();
        if constraint.references_field.is_some() || constraint.is_composite_foreign_key() {
            continue;
        }
        let Some(referenced) = constraint.references_table.as_deref() else {
            continue;
        };
        if normalize_relation_name(referenced.trim(), context)?.eq_ignore_ascii_case(table) {
            constraint.references_field = Some(schema_alter_constraints::referenced_primary_key(
                table,
                own_constraints,
            )?);
        }
    }
    Ok(())
}

/// The PRIMARY KEY and UNIQUE columns of the table being created, with their
/// types.
fn own_unique_fields(
    fields: &[crate::sql::ast::FieldDefinition],
    own_constraints: &[crate::catalog::FieldConstraint],
) -> Vec<(String, DataType)> {
    fields
        .iter()
        .filter(|field| {
            field.constraints.iter().any(|constraint| {
                crate::catalog::enforces_single_column_uniqueness(constraint, own_constraints)
            })
        })
        .map(|field| (field.name.trim().to_string(), field.data_type.clone()))
        .collect()
}

fn validate_and_bind_table_fields(
    fields: &mut [crate::sql::ast::FieldDefinition],
    name: &str,
    catalog: &Catalog,
    context: &BindingContext,
    own_unique_fields: &[(String, DataType)],
) -> Result<(), CassieError> {
    let mut seen = HashSet::new();
    let mut primary_key_field: Option<String> = None;
    let mut primary_key_ordinals = HashSet::new();
    for field in fields {
        if matches!(field.data_type, DataType::JsonPath) {
            return Err(CassieError::Unsupported(
                "JSONPATH is supported for expressions, not table columns".to_string(),
            ));
        }
        if matches!(field.data_type, DataType::Vector(_))
            && catalog.get_extension(&context.database, "vector").is_none()
        {
            return Err(cassie_runtime::DiagnosticError::new(
                "42704",
                "type \"vector\" does not exist",
            )
            .into());
        }
        let field_name = field.name.trim();
        if field_name.is_empty() {
            return Err(CassieError::Planner(
                "CREATE TABLE field names cannot be empty".into(),
            ));
        }
        if let DataType::Composite(descriptor) = &field.data_type {
            if descriptor.is_anonymous() {
                return Err(cassie_runtime::DiagnosticError::new(
                    "42P16",
                    format!("column \"{field_name}\" has pseudo-type record"),
                )
                .into());
            }
            if own_unique_fields
                .iter()
                .any(|(unique, _)| unique == field_name)
            {
                return Err(CassieError::Unsupported(format!(
                    "composite column \"{field_name}\" cannot be PRIMARY KEY or UNIQUE in this version"
                )));
            }
        }
        super::validate_not_internal_identity_field(field_name)?;
        crate::sql::with_catalog_types(catalog, context, || {
            schema_defaults::bind_constraint_defaults(
                field_name,
                &field.data_type,
                &mut field.constraints,
                context,
            )
        })?;

        if !seen.insert(field_name.to_string()) {
            return Err(CassieError::Planner(format!(
                "CREATE TABLE field '{field_name}' is defined more than once"
            )));
        }

        for constraint in &field.constraints {
            if constraint.primary_key {
                let ordinal = constraint.primary_key_ordinal;
                if let Some(previous) = &primary_key_field {
                    if ordinal.is_none_or(|ordinal| !primary_key_ordinals.insert(ordinal)) {
                        return Err(CassieError::from(cassie_runtime::DiagnosticError::new("42P16", format!(
                            "multiple primary keys defined on '{name}': '{previous}' and '{field_name}'"
                        ))));
                    }
                } else if ordinal.is_none_or(|ordinal| !primary_key_ordinals.insert(ordinal)) {
                    return Err(CassieError::Planner(format!(
                        "invalid primary key ordinal on '{name}.{field_name}'"
                    )));
                }
                primary_key_field.get_or_insert_with(|| field_name.to_string());
            }
        }
        bind_field_references(
            &mut field.constraints,
            (field_name, &field.data_type),
            (name, own_unique_fields),
            catalog,
            context,
        )?;

        field.name = field_name.to_string();
    }

    if primary_key_ordinals.len() > 1
        && !(1..=u32::try_from(primary_key_ordinals.len()).unwrap_or(u32::MAX))
            .all(|ordinal| primary_key_ordinals.contains(&ordinal))
    {
        return Err(CassieError::Planner(format!(
            "invalid composite primary key ordinals on '{name}'"
        )));
    }
    Ok(())
}

/// Binds the FOREIGN KEY constraints of one column of the table `table` being
/// created.
fn bind_field_references(
    constraints: &mut [crate::catalog::FieldConstraint],
    (field_name, data_type): (&str, &DataType),
    (table, own_unique_fields): (&str, &[(String, DataType)]),
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for constraint in constraints {
        if constraint.is_composite_foreign_key() {
            continue;
        }
        if !bind_self_foreign_key_reference(
            constraint,
            (field_name, data_type),
            (table, own_unique_fields),
            context,
        )? {
            schema_alter_constraints::bind_foreign_key_reference(
                constraint,
                field_name,
                (table, Some(data_type), None),
                catalog,
                context,
            )?;
        }
    }
    Ok(())
}

/// Binds the FOREIGN KEY constraints over several columns, once the columns of
/// the table `table` being created are known.
fn bind_composite_foreign_keys(
    fields: &mut [crate::sql::ast::FieldDefinition],
    table: &str,
    own_constraints: &[crate::catalog::FieldConstraint],
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let columns = fields
        .iter()
        .map(|field| (field.name.clone(), field.data_type.clone()))
        .collect::<Vec<_>>();
    let keys = composite_foreign_keys::OwnKeys::of(own_constraints);
    let owner = composite_foreign_keys::Owner {
        table,
        columns: &columns,
        new_keys: Some(&keys),
    };
    fields
        .iter_mut()
        .flat_map(|field| &mut field.constraints)
        .filter(|constraint| constraint.is_composite_foreign_key())
        .try_for_each(|constraint| {
            composite_foreign_keys::bind(constraint, &owner, catalog, context)
        })
}

pub fn canonical_relation_path(name: &str) -> Result<IdentifierPath, CassieError> {
    IdentifierPath::parse(name).map_err(CassieError::Planner)
}

/// Binds a FOREIGN KEY that references the table being created, which is not
/// in the catalog yet, against the statement's own PRIMARY KEY and UNIQUE
/// columns. Returns `false` when the reference names another table.
fn bind_self_foreign_key_reference(
    constraint: &mut crate::catalog::FieldConstraint,
    (field_label, referencing): (&str, &DataType),
    (table, own_unique_fields): (&str, &[(String, DataType)]),
    context: &BindingContext,
) -> Result<bool, CassieError> {
    let (Some(referenced_table), Some(referenced_field)) = (
        constraint.references_table.as_deref(),
        constraint.references_field.as_deref(),
    ) else {
        return Ok(false);
    };
    if !normalize_relation_name(referenced_table.trim(), context)?.eq_ignore_ascii_case(table) {
        return Ok(false);
    }
    let Some((declared, referenced)) = own_unique_fields.iter().find(|(field, _)| {
        crate::sql::ColumnIdentifierPath::reference_matches_stored(referenced_field, field)
    }) else {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new("42830", format!(
            "foreign key on '{field_label}' must reference a primary or unique key on '{table}.{referenced_field}'"
        ))));
    };
    let key = (declared.as_str(), referenced);
    schema_alter_constraints::require_comparable_key(constraint, table, referencing, key)?;
    constraint.references_field = Some(declared.clone());
    constraint.references_table = Some(table.to_string());
    Ok(true)
}

/// SERIAL sequence names are derived while parsing, before the table name is
/// qualified, so rederive them from the bound table name.
///
/// An unqualified table in the default schema keeps its legacy bare sequence
/// name, so catalogs written by earlier versions still resolve. Every other
/// table, including an unqualified one resolved through a non-default
/// `search_path` schema, gets a sequence in its own schema, which keeps
/// same-named tables in different schemas apart and lets a schema rename carry
/// the sequence with the table.
fn requalify_serial_sequences(
    statement: &mut crate::sql::ast::CreateTableStatement,
    bound_table: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let preserve_legacy_serial_name = matches!(
        crate::catalog::parse_name(statement.table.trim()).map_err(CassieError::Planner)?,
        crate::catalog::ParsedName::Unqualified(_)
    ) && crate::catalog::relation_schema_name(bound_table)
        .eq_ignore_ascii_case(crate::catalog::DEFAULT_SCHEMA)
        && context.keeps_bare_sequence_name(bound_table);
    for field in &mut statement.fields {
        for constraint in &mut field.constraints {
            let Some(sequence) = constraint.default_sequence.as_deref() else {
                continue;
            };
            let sequence = if constraint.default_sequence_owned.is_owned() {
                let wanted = crate::catalog::serial_sequence_name(bound_table, &field.name);
                let free = crate::catalog::free_sequence_name(catalog, &wanted, &context.database)?;
                if preserve_legacy_serial_name {
                    crate::catalog::canonical_identifier_component(&crate::catalog::local_name(
                        &free,
                    ))
                } else {
                    free
                }
            } else {
                resolve_default_sequence(sequence, bound_table, catalog, context)?
            };
            constraint.default_expression =
                Some(crate::catalog::canonical_nextval_expression(&sequence));
            constraint.default_sequence = Some(sequence);
        }
    }
    Ok(())
}

pub fn resolve_default_sequence(
    sequence: &str,
    bound_table: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    let (schema, name) = match crate::catalog::parse_name(sequence).map_err(CassieError::Planner)? {
        crate::catalog::ParsedName::Unqualified(name) => {
            for schema in &context.search_path {
                let candidate =
                    crate::catalog::canonical_relation_name(&context.database, schema, &name);
                if catalog.sequence_exists(&candidate) {
                    return Ok(candidate);
                }
            }
            // Nothing on the path: the schema of the table, as before.
            let table_schema = crate::catalog::relation_schema_name(bound_table);
            return Ok(crate::catalog::canonical_relation_name(
                &context.database,
                &table_schema,
                &name,
            ));
        }
        crate::catalog::ParsedName::SchemaQualified { schema, name } => (schema, name),
        crate::catalog::ParsedName::DatabaseQualified {
            database,
            schema,
            name,
        } => {
            if !database.eq_ignore_ascii_case(&context.database) {
                return Err(CassieError::Unsupported(
                    "cross-database sequence references are not supported".to_string(),
                ));
            }
            (schema, name)
        }
    };
    Ok(crate::catalog::canonical_relation_name(
        &context.database,
        &schema,
        &name,
    ))
}
