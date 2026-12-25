use super::{
    normalize_relation_name, AlterSequenceStatement, AlterTableOperation, BindingContext, Catalog,
    CreateSequenceStatement, DropSequenceStatement, HashSet,
};
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;

pub(super) fn bind_create_sequence(
    mut statement: CreateSequenceStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<CreateSequenceStatement, CassieError> {
    let name = super::normalize_new_relation_name(statement.name.trim(), context, catalog)?;
    if name.is_empty() {
        return Err(CassieError::Planner(
            "CREATE SEQUENCE requires a name".into(),
        ));
    }
    catalog.reject_composite_relation_name(&name)?;
    catalog.reject_domain_relation_name(&name)?;
    if !statement.if_not_exists && catalog.sequence_exists(&name) {
        return Err(cassie_runtime::DiagnosticError::new(
            "42P07",
            format!("sequence '{name}' already exists"),
        )
        .into());
    }
    statement.name = name;
    if let Some(crate::sql::ast::SequenceOwnedBy::Column { table, column }) =
        &mut statement.owned_by
    {
        *table = super::resolve_relation_name(table, catalog, context)?;
        require_same_schema(&statement.name, table)?;
        // `IF NOT EXISTS` of a sequence that is there does nothing.
        if !(statement.if_not_exists && catalog.sequence_exists(&statement.name)) {
            bind_owner_column(table, column, catalog)?;
        }
    }
    Ok(statement)
}

/// Binds the unqualified target of `ALTER SEQUENCE ... RENAME TO` in the
/// sequence's own schema, independent of the search path.
pub(super) fn bind_sequence_rename_target(
    source: &str,
    target: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<String, CassieError> {
    let next = super::schema::rename_target_in_source_schema(source, target.trim(), context)?;
    if catalog.sequence_exists(&next)
        || catalog.relation_exists(&next)
        || catalog.all_indexes_snapshot().iter().any(|index| {
            crate::catalog::scope::derive_scoped_name(&index.collection, |_| {
                crate::catalog::local_name(&index.name).clone()
            })
            .eq_ignore_ascii_case(&next)
        })
    {
        return Err(cassie_runtime::DiagnosticError::new(
            "42P07",
            format!(
                "relation \"{}\" already exists",
                crate::catalog::local_name(&next)
            ),
        )
        .into());
    }
    Ok(next)
}

/// Refuses an owner column that the table does not have (`42703`), and names it
/// as the table declares it, which is how the column is looked up later.
fn bind_owner_column(
    table: &str,
    column: &mut String,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    let Some(schema) = catalog.get_schema(table) else {
        return Ok(());
    };
    let Some(declared) = schema.fields.iter().find(|field| {
        crate::sql::ColumnIdentifierPath::reference_matches_stored(column.as_str(), &field.name)
    }) else {
        let missing = crate::sql::ColumnIdentifierPath::parse(column)
            .map_or_else(|_| column.clone(), |path| path.final_name().to_owned());
        return Err(cassie_runtime::DiagnosticError::new(
            "42703",
            format!(
                "column \"{missing}\" of relation \"{}\" does not exist",
                crate::catalog::local_name(table)
            ),
        )
        .into());
    };
    // The statement holds SQL identifiers, so the name is quoted.
    *column = format!("\"{}\"", declared.name.replace('"', "\"\""));
    Ok(())
}

/// As in PostgreSQL, a column owns only a sequence of its own schema.
fn require_same_schema(sequence: &str, table: &str) -> Result<(), CassieError> {
    use crate::catalog::ParsedName;
    let schema = |name: &str| match crate::catalog::parse_name(name) {
        Ok(
            ParsedName::DatabaseQualified { schema, .. }
            | ParsedName::SchemaQualified { schema, .. },
        ) => schema,
        _ => crate::catalog::DEFAULT_SCHEMA.to_string(),
    };
    if schema(sequence) != schema(table) {
        return Err(cassie_runtime::DiagnosticError::new(
            "55000",
            "sequence must be in same schema as table it is linked to",
        )
        .into());
    }
    Ok(())
}

/// Resolves an existing sequence through the search path.
pub(super) fn resolve_sequence_name(
    raw: &str,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Option<String>, CassieError> {
    let qualified = normalize_relation_name(raw.trim(), context)?;
    if catalog.sequence_exists(&qualified) {
        return Ok(Some(qualified));
    }
    if let Ok(crate::catalog::ParsedName::Unqualified(name)) = crate::catalog::parse_name(raw) {
        for schema in context.relation_search_order() {
            let candidate =
                crate::catalog::canonical_relation_name(&context.database, schema, &name);
            if catalog.sequence_exists(&candidate) {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

pub(super) fn bind_alter_sequence(
    mut statement: AlterSequenceStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<AlterSequenceStatement, CassieError> {
    let found = match resolve_sequence_name(&statement.name, catalog, context)? {
        Some(name) => {
            statement.name = name;
            true
        }
        None if statement.if_exists => false,
        None => {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Sequence,
                name: statement.name,
            });
        }
    };
    if let Some(crate::sql::ast::SequenceOwnedBy::Column { table, column }) =
        &mut statement.owned_by
    {
        *table = super::resolve_relation_name(table, catalog, context)?;
        if found {
            require_same_schema(&statement.name, table)?;
            bind_owner_column(table, column, catalog)?;
        }
    }
    if let (Some(next), true) = (statement.rename_to.as_deref(), found) {
        statement.rename_to = Some(bind_sequence_rename_target(
            &statement.name,
            next,
            catalog,
            context,
        )?);
    }
    Ok(statement)
}

/// Whether `name` is the name of a sequence.
pub(crate) fn finds_sequence(name: &str, catalog: &Catalog, context: &BindingContext) -> bool {
    resolve_sequence_name(name, catalog, context).is_ok_and(|found| found.is_some())
}

pub(super) fn bind_drop_sequence(
    mut statement: DropSequenceStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<DropSequenceStatement, CassieError> {
    let mut names = Vec::with_capacity(1 + statement.additional_names.len());
    for raw in std::iter::once(&statement.name).chain(&statement.additional_names) {
        let name = resolve_sequence_name(raw, catalog, context)?
            .map_or_else(|| normalize_relation_name(raw.trim(), context), Ok)?;
        if name.is_empty() {
            return Err(CassieError::Planner("DROP SEQUENCE requires a name".into()));
        }
        if !statement.if_exists && !catalog.sequence_exists(&name) {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Sequence,
                name,
            });
        }
        names.push(name);
    }
    statement.name = names.remove(0);
    statement.additional_names = names;
    Ok(statement)
}

pub(super) fn validate_alter_column_operation(
    table: &str,
    operation: &AlterTableOperation,
    existing_fields: &HashSet<String>,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    match operation {
        AlterTableOperation::AlterColumnSetDefault {
            field,
            default_sequence,
            ..
        } => {
            validate_alter_column_field(table, "SET DEFAULT", field, existing_fields)?;
            if let Some(sequence) = default_sequence {
                if !catalog.sequence_exists(sequence) {
                    return Err(CassieError::CatalogObjectNotFound {
                        kind: CatalogObjectKind::Sequence,
                        name: sequence.clone(),
                    });
                }
            }
        }
        AlterTableOperation::AlterColumnDropDefault { field }
        | AlterTableOperation::AlterColumnSetNotNull { field }
        | AlterTableOperation::AlterColumnStorage { field, .. }
        | AlterTableOperation::AlterColumnDropNotNull { field }
        | AlterTableOperation::AlterColumnIdentity { field, .. }
        | AlterTableOperation::AlterColumnType { field, .. } => {
            validate_alter_column_field(table, "ALTER COLUMN", field, existing_fields)?;
        }
        _ => {}
    }

    Ok(())
}

fn validate_alter_column_field(
    table: &str,
    operation: &str,
    field: &str,
    existing_fields: &HashSet<String>,
) -> Result<(), CassieError> {
    let name = field.trim();
    if name.is_empty() {
        return Err(CassieError::Planner(format!(
            "ALTER TABLE ALTER COLUMN {operation} requires a field"
        )));
    }
    if !existing_fields
        .iter()
        .any(|field| crate::sql::ColumnIdentifierPath::matches_stored_field(name, field))
    {
        return Err(super::schema::undefined_column(format!(
            "ALTER TABLE '{table}' has no field '{name}'"
        )));
    }
    Ok(())
}
