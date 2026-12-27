use super::{
    composite_foreign_keys, resolve_relation_name, AlterTableOperation, BindingContext, Catalog,
    CollectionSchema,
};
use crate::sql::ast::Expr;
use crate::sql::binder::assignment_casts::{foreign_key_comparable, incomparable_foreign_key};
use crate::types::DataType;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use cassie_runtime::DiagnosticError;

/// The actions of one statement in the order in which they are bound and run.
/// As in `PostgreSQL`, columns and constraints are dropped before anything else,
/// so that a statement can replace a column or use a freed name. A statement that
/// changes a column type and adds a foreign key, or drops a constraint, follows
/// the other passes too (type changes, other actions, other constraints, foreign
/// keys), so that the key is checked, and built, on the types and values that the
/// statement leaves behind.
/// Other actions keep their order, and so does a statement that renames, which
/// `PostgreSQL` takes only alone. In every statement a type change runs before
/// the action that drops a column its `USING` reads.
pub(super) fn in_key_order(operations: &[AlterTableOperation]) -> Vec<AlterTableOperation> {
    let mut ordered = operations.to_vec();
    let changes_type = |operation: &AlterTableOperation| {
        matches!(operation, AlterTableOperation::AlterColumnType { .. })
    };
    let renames = |operation: &AlterTableOperation| {
        matches!(
            operation,
            AlterTableOperation::RenameColumn { .. } | AlterTableOperation::RenameTo { .. }
        )
    };
    let by_passes = ordered.iter().any(changes_type)
        && ordered.iter().any(|operation| {
            adds_foreign_key(operation)
                || matches!(operation, AlterTableOperation::DropConstraint { .. })
        });
    if !ordered.iter().any(renames) {
        ordered.sort_by_key(|operation| match operation {
            AlterTableOperation::DropColumn { .. } | AlterTableOperation::DropConstraint { .. } => {
                0
            }
            AlterTableOperation::AlterColumnType { .. } if by_passes => 1,
            AlterTableOperation::AddConstraint { .. }
                if by_passes && adds_foreign_key(operation) =>
            {
                4
            }
            AlterTableOperation::AddConstraint { .. } if by_passes => 3,
            _ => 2,
        });
    }
    for position in 1..ordered.len() {
        let (earlier, change) = ordered.split_at(position);
        let first = earlier
            .iter()
            .position(|action| drops_column_read_by(action, &change[0]));
        if let Some(first) = first {
            ordered[first..=position].rotate_right(1);
        }
    }
    ordered
}

/// Whether `action` drops a column that the type change `change` of another
/// column reads.
fn drops_column_read_by(action: &AlterTableOperation, change: &AlterTableOperation) -> bool {
    let (
        AlterTableOperation::DropColumn { field: dropped, .. },
        AlterTableOperation::AlterColumnType { field, using, .. },
    ) = (action, change)
    else {
        return false;
    };
    dropped != field && reads(using, dropped)
}

fn reads(expression: &Expr, field: &str) -> bool {
    if let Expr::Column(name) = expression {
        return crate::sql::ColumnIdentifierPath::reference_field_key(name) == field;
    }
    expression
        .try_visit_children(|child| if reads(child, field) { Err(()) } else { Ok(()) })
        .is_err()
}

/// Gives `schema` the columns that the bound `operation` leaves.
pub(super) fn apply_bound_alter_to_schema(
    schema: &mut CollectionSchema,
    operation: &AlterTableOperation,
) {
    match operation {
        AlterTableOperation::AddColumn {
            field, data_type, ..
        } => {
            if !schema.fields.iter().any(|stored| {
                crate::sql::ColumnIdentifierPath::same_stored_field(&stored.name, field)
            }) {
                schema.fields.push(cassie_catalog::FieldMeta::declared(
                    field.clone(),
                    data_type.clone(),
                    false,
                    None,
                ));
            }
        }
        AlterTableOperation::DropColumn { field, .. } => {
            schema.fields.retain(|stored| stored.name != *field);
        }
        AlterTableOperation::RenameColumn { from, to } => {
            if let Some(stored) = schema.fields.iter_mut().find(|stored| stored.name == *from) {
                stored.name.clone_from(to);
            }
        }
        AlterTableOperation::AlterColumnType {
            field, data_type, ..
        } => {
            if let Some(stored) = schema
                .fields
                .iter_mut()
                .find(|stored| stored.name == *field)
            {
                stored.data_type.clone_from(data_type.flattened());
                stored.domain = data_type.domain().cloned();
            }
        }
        _ => {}
    }
}

fn adds_foreign_key(operation: &AlterTableOperation) -> bool {
    match operation {
        AlterTableOperation::AddColumn { constraints, .. }
        | AlterTableOperation::AddConstraint { constraints } => constraints
            .iter()
            .any(|constraint| constraint.references_table.is_some()),
        _ => false,
    }
}

/// Binds the constraints of `ALTER TABLE ... ADD CONSTRAINT` to stored names.
///
/// Each constraint column takes the child table's declared spelling, and each
/// FOREIGN KEY target is resolved exactly as `CREATE TABLE` resolves it, so the
/// executor and storage layers see the same keys on every DDL path.
pub(super) fn bind_alter_constraint_targets(
    operation: &mut AlterTableOperation,
    table: &str,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let attachment = match operation {
        AlterTableOperation::AddUniqueConstraintUsingIndex {
            constraint_name,
            index_name,
        } => Some((constraint_name.clone(), index_name.clone())),
        _ => None,
    };
    if let Some((constraint_name, index_name)) = attachment {
        bind_unique_index_attachment(
            operation,
            table,
            schema,
            catalog,
            constraint_name,
            &index_name,
        )?;
    }

    let (constraints, new_field) = match operation {
        AlterTableOperation::AddConstraint { constraints } => (constraints, None),
        AlterTableOperation::AddColumn {
            field,
            data_type,
            constraints,
            ..
        } => (constraints, Some((field.as_str(), &*data_type))),
        AlterTableOperation::AlterColumnSetDefault { field, .. }
        | AlterTableOperation::AlterColumnDropDefault { field }
        | AlterTableOperation::AlterColumnSetNotNull { field }
        | AlterTableOperation::AlterColumnStorage { field, .. }
        | AlterTableOperation::AlterColumnDropNotNull { field }
        | AlterTableOperation::AlterColumnIdentity { field, .. }
        | AlterTableOperation::AlterColumnType { field, .. }
        | AlterTableOperation::DropColumn { field, .. } => {
            use_declared_column_spelling(field, schema);
            return Ok(());
        }
        AlterTableOperation::RenameColumn { from, .. } => {
            use_declared_column_spelling(from, schema);
            return Ok(());
        }
        _ => return Ok(()),
    };

    if let Some((field, _)) = new_field {
        attach_existing_checks(constraints, field, schema)?;
    }
    for constraint in constraints {
        if let Some((field, _)) = new_field {
            constraint.use_declared_field_spelling(field);
        } else if let Some(declared) = schema.fields.iter().find(|field| {
            crate::sql::ColumnIdentifierPath::reference_matches_stored(
                constraint.field.trim(),
                &field.name,
            )
        }) {
            constraint.use_declared_field_spelling(&declared.name);
        }
        bind_constraint_include_fields(constraint, table, schema)?;
        if constraint.is_composite_foreign_key() {
            let owner = composite_foreign_keys::Owner {
                table,
                columns: &composite_foreign_keys::columns_of(schema),
                new_keys: None,
            };
            composite_foreign_keys::bind(constraint, &owner, catalog, context)?;
            continue;
        }
        let label = constraint.field.clone();
        let referencing = new_field.map(|(_, data_type)| data_type).or_else(|| {
            let mut fields = schema.fields.iter();
            let column = fields.find(|field| field.name == constraint.field)?;
            Some(&column.data_type)
        });
        let owner = (table, referencing, Some(schema));
        bind_foreign_key_reference(constraint, &label, owner, catalog, context)?;
    }

    Ok(())
}

/// A CHECK of an existing column must travel with that column, even if the
/// declaration also gives the new column its own default or NOT NULL rule.
fn attach_existing_checks(
    constraints: &mut Vec<crate::catalog::FieldConstraint>,
    new_field: &str,
    schema: &CollectionSchema,
) -> Result<(), CassieError> {
    use crate::sql::ColumnIdentifierPath;
    let mut attached = Vec::new();
    for constraint in constraints.iter_mut() {
        let Some(check) = &constraint.check else {
            continue;
        };
        if ColumnIdentifierPath::reference_matches_stored(&check.field, new_field) {
            continue;
        }
        let field = schema
            .fields
            .iter()
            .find(|field| ColumnIdentifierPath::reference_matches_stored(&check.field, &field.name))
            .ok_or_else(|| CassieError::UndefinedColumn(check.field.clone()))?;
        let mut rule = crate::catalog::FieldConstraint::new(field.name.clone());
        rule.check = constraint.check.take();
        rule.check_name = constraint.check_name.take();
        rule.definition_semantics_version = constraint.definition_semantics_version;
        rule.use_declared_field_spelling(&field.name);
        attached.push(rule);
    }
    constraints.extend(attached);
    Ok(())
}

fn bind_unique_index_attachment(
    operation: &mut AlterTableOperation,
    table: &str,
    schema: &CollectionSchema,
    catalog: &Catalog,
    constraint_name: Option<String>,
    index_name: &str,
) -> Result<(), CassieError> {
    let index =
        catalog
            .get_index(table, index_name)
            .ok_or_else(|| CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Index,
                name: index_name.to_string(),
            })?;
    validate_attachable_unique_index(&index)?;
    if catalog.get_constraints(table).iter().any(|constraint| {
        (constraint.unique || constraint.primary_key)
            && constraint
                .unique_constraint_name(table)
                .eq_ignore_ascii_case(&crate::catalog::local_name(&index.name))
    }) {
        return Err(CassieError::Planner(format!(
            "index '{}' already backs a table constraint",
            index.name
        )));
    }
    let fields = index.normalized_fields();
    let constraint_name =
        constraint_name.unwrap_or_else(|| crate::catalog::local_name(&index.name));
    let mut constraints = Vec::with_capacity(fields.len());
    for (position, index_field) in fields.iter().enumerate() {
        let Some(declared) = schema.fields.iter().find(|field| {
            crate::sql::ColumnIdentifierPath::same_stored_field(&field.name, index_field)
        }) else {
            return Err(CassieError::Planner(format!(
                "UNIQUE USING INDEX references unknown column '{index_field}'"
            )));
        };
        let mut constraint = crate::catalog::FieldConstraint::new(declared.name.clone());
        constraint.unique = true;
        constraint.unique_name = Some(constraint_name.clone());
        constraint.unique_ordinal = Some(u32::try_from(position + 1).unwrap_or(u32::MAX));
        constraint.constraint_index_name = Some(index.name.clone());
        constraint.unique_null_policy = if index.nulls_not_distinct() {
            crate::catalog::UniqueNullPolicy::NotDistinct
        } else {
            crate::catalog::UniqueNullPolicy::Distinct
        };
        if position == 0 {
            constraint.constraint_index_include_fields = index.normalized_include_fields();
            constraint.constraint_index_options = index
                .options
                .iter()
                .filter(|(name, _)| !name.starts_with("__cassie_"))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
        }
        constraints.push(constraint);
    }
    *operation = AlterTableOperation::AddConstraint { constraints };
    Ok(())
}

fn bind_constraint_include_fields(
    constraint: &mut crate::catalog::FieldConstraint,
    table: &str,
    schema: &CollectionSchema,
) -> Result<(), CassieError> {
    for include_field in &mut constraint.constraint_index_include_fields {
        let include_key = crate::sql::ColumnIdentifierPath::stored_field_key(include_field);
        let Some(declared) = schema.fields.iter().find(|field| {
            crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == include_key
        }) else {
            return Err(CassieError::Planner(format!(
                "INCLUDE field '{include_field}' does not exist on collection '{table}'"
            )));
        };
        include_field.clone_from(&declared.name);
    }
    Ok(())
}

fn validate_attachable_unique_index(index: &crate::catalog::IndexMeta) -> Result<(), CassieError> {
    if !index.can_back_unique_constraint() {
        return Err(CassieError::Unsupported(format!(
            "index '{}' cannot back a UNIQUE constraint",
            index.name
        )));
    }
    Ok(())
}

/// Rewrites a column named by `ALTER COLUMN` or `DROP COLUMN` to the declared
/// spelling, which is the key stored payloads and constraint
/// metadata use; the parser preserved the SQL delimiter state in its lookup
/// key.
fn use_declared_column_spelling(field: &mut String, schema: &CollectionSchema) {
    if let Some(declared) = schema.fields.iter().find(|declared| {
        crate::sql::ColumnIdentifierPath::reference_matches_stored(field.trim(), &declared.name)
    }) {
        declared.name.clone_into(field);
    }
}

/// The column that `REFERENCES table` without a column list names: the primary
/// key among the table's `constraints`.
pub(super) fn referenced_primary_key(
    table: &str,
    constraints: &[crate::catalog::FieldConstraint],
) -> Result<String, CassieError> {
    let mut keys = constraints
        .iter()
        .filter(|constraint| constraint.primary_key);
    let Some(key) = keys.next() else {
        let table = crate::catalog::local_name(table);
        return Err(DiagnosticError::new(
            "42704",
            format!("there is no primary key for referenced table \"{table}\""),
        )
        .into());
    };
    if keys.next().is_some() {
        return Err(DiagnosticError::new(
            "42830",
            "number of referencing and referenced columns for foreign key disagree",
        )
        .into());
    }
    Ok(crate::sql::ColumnIdentifierPath::stored_field_key(
        &key.field,
    ))
}

/// Resolves a FOREIGN KEY's referenced relation and column to their stored
/// names and checks that the column is backed by a primary or unique key.
/// Constraints without a reference are left unchanged.
pub(super) fn bind_foreign_key_reference(
    constraint: &mut crate::catalog::FieldConstraint,
    field_label: &str,
    (owner, referencing, altered): (&str, Option<&DataType>, Option<&CollectionSchema>),
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let Some(table) = constraint.references_table.as_deref() else {
        return Ok(());
    };
    let table = resolve_relation_name(table, catalog, context)?;
    if !catalog.exists(&table) {
        return Err(CassieError::CollectionNotFound(table));
    }
    let referenced_schema = catalog
        .get_schema(&table)
        .ok_or_else(|| CassieError::CollectionNotFound(table.clone()))?;
    let reference_field = match &constraint.references_field {
        Some(field) => field.clone(),
        None => referenced_primary_key(&table, &catalog.get_constraints(&table))?,
    };
    let Some(referenced) = referenced_schema.fields.iter().find(|entry| {
        crate::sql::ColumnIdentifierPath::reference_matches_stored(&reference_field, &entry.name)
    }) else {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new("42703", format!(
            "foreign key on '{field_label}' references missing field '{reference_field}' on '{table}'"
        ))));
    };
    let reference_field = referenced.name.clone();

    let references_supported = catalog.has_unique_key_on(&table, &reference_field, None);

    if !references_supported {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new("42830", format!(
            "foreign key on '{field_label}' must reference a primary or unique key on '{table}.{reference_field}'"
        ))));
    }

    if let Some(referencing) = referencing {
        // A key to the table itself joins the columns as the statement leaves them.
        let referenced_type = altered
            .filter(|_| table.eq_ignore_ascii_case(owner))
            .and_then(|schema| {
                let mut fields = schema.fields.iter();
                fields.find(|entry| entry.name == reference_field)
            })
            .map_or(&referenced.data_type, |entry| &entry.data_type);
        let key = (reference_field.as_str(), referenced_type);
        require_comparable_key(constraint, owner, referencing, key)?;
    }

    constraint.references_table = Some(table);
    constraint.references_field = Some(reference_field);
    super::temporary_references::check_key(owner, constraint)
}

/// Refuses a foreign key of the table `owner` between types that PostgreSQL
/// cannot compare.
pub(super) fn require_comparable_key(
    constraint: &crate::catalog::FieldConstraint,
    owner: &str,
    referencing: &DataType,
    (key, referenced): (&str, &DataType),
) -> Result<(), CassieError> {
    if foreign_key_comparable(referencing, referenced) {
        return Ok(());
    }
    let name = constraint.foreign_key_constraint_name(owner);
    let column = (constraint.field.as_str(), referencing);
    Err(incomparable_foreign_key(&name, column, (key, referenced)).into())
}
