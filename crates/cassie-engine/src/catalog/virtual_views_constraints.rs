use std::collections::BTreeSet;

use crate::app::CassieSession;
use crate::catalog::{
    local_name, relation_belongs_to_database, relation_schema_name, Catalog, DomainTypeMeta,
    FieldConstraint, IndexKind, RoleObjectPrivilege,
};
use crate::types::{ColumnName, DataType, SqlArray, Value};

use super::virtual_views_pg::column_numbers::ColumnNumbers;
use super::VirtualRow;

const KEY_PRIVILEGES: &[RoleObjectPrivilege] = &[
    RoleObjectPrivilege::Select,
    RoleObjectPrivilege::Insert,
    RoleObjectPrivilege::Update,
];
const CONSTRAINT_PRIVILEGES: &[RoleObjectPrivilege] = &[
    RoleObjectPrivilege::Insert,
    RoleObjectPrivilege::Update,
    RoleObjectPrivilege::Delete,
];

fn visible(
    catalog: &Catalog,
    database: Option<&str>,
    session: Option<&CassieSession>,
    table: &str,
    privileges: &[RoleObjectPrivilege],
) -> bool {
    database.is_none_or(|database| relation_belongs_to_database(table, database))
        && session.is_none_or(|session| {
            session.can_see_constraint(catalog, database.unwrap_or("postgres"), table, privileges)
        })
}

pub(super) fn table_constraints_schema() -> Vec<(String, DataType)> {
    vec![
        text("table_schema"),
        text("table_name"),
        text("constraint_name"),
        text("constraint_type"),
    ]
}

pub(super) fn key_column_usage_schema() -> Vec<(String, DataType)> {
    vec![
        text("table_schema"),
        text("table_name"),
        text("column_name"),
        text("constraint_name"),
        int("ordinal_position"),
        int("position_in_unique_constraint"),
    ]
}

pub(super) fn referential_constraints_schema() -> Vec<(String, DataType)> {
    vec![
        text("constraint_schema"),
        text("constraint_name"),
        text("unique_constraint_schema"),
        text("unique_constraint_name"),
        text("match_option"),
        text("update_rule"),
        text("delete_rule"),
    ]
}

pub(super) fn pg_constraint_schema() -> Vec<(String, DataType)> {
    vec![
        int("oid"),
        ("conname".to_owned(), DataType::Name),
        super::virtual_views_pg::oid("conrelid"),
        int("conrelid_oid"),
        ("contype".to_owned(), DataType::Char { length: Some(1) }),
        super::virtual_views_pg::oid("conindid"),
        int("conindid_oid"),
        super::virtual_views_pg::oid("connamespace"),
        int("connamespace_oid"),
        key_array("conkey"),
        super::virtual_views_pg::oid("confrelid"),
        int("confrelid_oid"),
        key_array("confkey"),
        bool("conenforced"),
        bool("convalidated"),
        bool("condeferrable"),
        bool("condeferred"),
        super::virtual_views_pg::oid("conparentid"),
        bool("conperiod"),
        super::virtual_views_pg::oid("contypid"),
        bool("connoinherit"),
        bool("conislocal"),
        int("coninhcount"),
    ]
}

pub(super) fn table_constraints(
    catalog: &Catalog,
    current_database: Option<&str>,
    session: Option<&CassieSession>,
) -> Vec<VirtualRow> {
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for collection in catalog.list_collections_canonical() {
        if !visible(
            catalog,
            current_database,
            session,
            &collection.name,
            CONSTRAINT_PRIVILEGES,
        ) {
            continue;
        }
        let constraints = catalog.get_constraints(&collection.name);
        for constraint in &constraints {
            if constraint.primary_key {
                push_table_constraint(
                    &mut rows,
                    &mut seen,
                    &collection.name,
                    &constraint_name(&collection.name, constraint, ConstraintKind::PrimaryKey),
                    "PRIMARY KEY",
                );
            }
            if lists_unique(&constraints, &collection.name, constraint) {
                push_table_constraint(
                    &mut rows,
                    &mut seen,
                    &collection.name,
                    &constraint_name(&collection.name, constraint, ConstraintKind::Unique),
                    "UNIQUE",
                );
            }
            if constraint.check.is_some() {
                push_table_constraint(
                    &mut rows,
                    &mut seen,
                    &collection.name,
                    &constraint_name(&collection.name, constraint, ConstraintKind::Check),
                    "CHECK",
                );
            }
            // The standard has no type of its own for NOT NULL.
            if constraint.not_null {
                push_table_constraint(
                    &mut rows,
                    &mut seen,
                    &collection.name,
                    &not_null_constraint_name(&collection.name, constraint),
                    "CHECK",
                );
            }
            if constraint.references_table.is_some() && constraint.references_field.is_some() {
                push_table_constraint(
                    &mut rows,
                    &mut seen,
                    &collection.name,
                    &constraint_name(&collection.name, constraint, ConstraintKind::ForeignKey),
                    "FOREIGN KEY",
                );
            }
        }
    }
    rows.sort_by_key(row_sort_key);
    rows
}

pub(super) fn key_column_usage(
    catalog: &Catalog,
    current_database: Option<&str>,
    session: Option<&CassieSession>,
) -> Vec<VirtualRow> {
    let mut rows = Vec::new();
    for collection in catalog.list_collections_canonical() {
        if !visible(
            catalog,
            current_database,
            session,
            &collection.name,
            KEY_PRIVILEGES,
        ) {
            continue;
        }
        let constraints = catalog.get_constraints(&collection.name);
        for constraint in &constraints {
            if constraint.primary_key {
                rows.push(key_column_usage_row(
                    &collection.name,
                    &constraint.field,
                    &constraint_name(&collection.name, constraint, ConstraintKind::PrimaryKey),
                    constraint.primary_key_ordinal.unwrap_or(1),
                    None,
                ));
            }
            if lists_unique(&constraints, &collection.name, constraint) {
                rows.push(key_column_usage_row(
                    &collection.name,
                    &constraint.field,
                    &constraint_name(&collection.name, constraint, ConstraintKind::Unique),
                    constraint.unique_ordinal.unwrap_or(1),
                    None,
                ));
            }
            if constraint.references_table.is_some() && constraint.references_field.is_some() {
                let ordinal = constraint.foreign_key_ordinal.unwrap_or(1);
                rows.push(key_column_usage_row(
                    &collection.name,
                    &constraint.field,
                    &constraint_name(&collection.name, constraint, ConstraintKind::ForeignKey),
                    ordinal,
                    Some(ordinal),
                ));
            }
        }
    }
    rows.sort_by_key(row_sort_key);
    rows
}

pub(super) fn referential_constraints(
    catalog: &Catalog,
    current_database: Option<&str>,
    session: Option<&CassieSession>,
) -> Vec<VirtualRow> {
    let mut rows = Vec::new();
    for collection in catalog.list_collections_canonical() {
        if !visible(
            catalog,
            current_database,
            session,
            &collection.name,
            CONSTRAINT_PRIVILEGES,
        ) {
            continue;
        }
        for constraint in catalog.get_constraints(&collection.name) {
            if constraint.references_table.is_none() || constraint.references_field.is_none() {
                continue;
            }
            let referenced_table = constraint.references_table.as_deref().unwrap_or_default();
            rows.push(vec![
                string("constraint_schema", relation_schema_name(&collection.name)),
                string(
                    "constraint_name",
                    constraint_name(&collection.name, &constraint, ConstraintKind::ForeignKey),
                ),
                string(
                    "unique_constraint_schema",
                    relation_schema_name(referenced_table),
                ),
                string(
                    "unique_constraint_name",
                    referenced_unique_constraint_name(catalog, &constraint),
                ),
                string("match_option", "NONE"),
                string(
                    "update_rule",
                    constraint
                        .foreign_key_on_update
                        .clone()
                        .unwrap_or_else(|| "NO ACTION".to_string()),
                ),
                string(
                    "delete_rule",
                    constraint
                        .foreign_key_on_delete
                        .clone()
                        .unwrap_or_else(|| "NO ACTION".to_string()),
                ),
            ]);
        }
    }
    rows.sort_by_key(row_sort_key);
    rows
}

pub(super) fn pg_constraint(
    numbers: &ColumnNumbers<'_>,
    current_database: Option<&str>,
) -> Vec<VirtualRow> {
    let catalog = numbers.catalog();
    let mut rows = Vec::new();
    for collection in catalog.list_collections_canonical() {
        if current_database
            .is_some_and(|database| !relation_belongs_to_database(&collection.name, database))
        {
            continue;
        }
        let constraints = catalog.get_constraints(&collection.name);
        push_table_rows(numbers, &collection.name, &constraints, &mut rows);
    }
    push_domain_constraints(catalog, current_database, &mut rows);
    rows.sort_by_key(row_sort_key);
    rows
}

/// One row for each constraint of a table; a key over several columns lists
/// them all.
fn push_table_rows(
    numbers: &ColumnNumbers<'_>,
    collection: &str,
    constraints: &[FieldConstraint],
    rows: &mut Vec<VirtualRow>,
) {
    let mut listed = BTreeSet::new();
    for constraint in constraints {
        for (kind, code) in [
            (ConstraintKind::PrimaryKey, "p"),
            (ConstraintKind::Unique, "u"),
            (ConstraintKind::Check, "c"),
            (ConstraintKind::ForeignKey, "f"),
        ] {
            let Some(name) = constraint_kind_name(constraints, collection, constraint, kind) else {
                continue;
            };
            let members = if matches!(kind, ConstraintKind::Check) {
                vec![constraint]
            } else if listed.insert((code, name.clone())) {
                constraint_members(constraints, collection, kind, &name)
            } else {
                continue;
            };
            rows.push(pg_constraint_row(
                numbers, collection, &name, code, &members,
            ));
        }
        if constraint.not_null {
            let name = not_null_constraint_name(collection, constraint);
            rows.push(pg_constraint_row(
                numbers,
                collection,
                &name,
                "n",
                &[constraint],
            ));
        }
    }
}

/// The columns of the constraint `name`, in the order of its key.
fn constraint_members<'a>(
    constraints: &'a [FieldConstraint],
    collection: &str,
    kind: ConstraintKind,
    name: &str,
) -> Vec<&'a FieldConstraint> {
    let mut members = constraints
        .iter()
        .filter(|constraint| {
            constraint_kind_name(constraints, collection, constraint, kind).as_deref() == Some(name)
        })
        .collect::<Vec<_>>();
    members.sort_by_key(|constraint| {
        match kind {
            ConstraintKind::PrimaryKey => constraint.primary_key_ordinal,
            ConstraintKind::Unique => constraint.unique_ordinal,
            ConstraintKind::ForeignKey => constraint.foreign_key_ordinal,
            ConstraintKind::Check => None,
        }
        .unwrap_or(1)
    });
    members
}

fn domain_types(catalog: &Catalog, current_database: Option<&str>) -> Vec<DomainTypeMeta> {
    current_database.map_or_else(
        || catalog.list_domain_types(),
        |database| catalog.list_domain_types_for_database(database),
    )
}

fn push_domain_constraints(
    catalog: &Catalog,
    current_database: Option<&str>,
    rows: &mut Vec<VirtualRow>,
) {
    for domain in domain_types(catalog, current_database) {
        let namespace =
            crate::catalog::canonical_schema_name(&domain.database, &domain.schema_name());
        for check in &domain.checks {
            rows.push(constraint_cells(&ConstraintCells {
                oid: super::virtual_views_pg::constraint_oid(&domain.name, &check.name),
                name: &check.name,
                kind: "c",
                relation: 0,
                domain: i64::from(domain.type_oid()),
                index: 0,
                namespace: super::virtual_views_pg::namespace_oid(catalog, &namespace),
                key: None,
                referenced: 0,
                referenced_key: None,
                validated: check.validated,
            }));
        }
    }
}

pub(super) fn definition_by_oid(
    catalog: &Catalog,
    current_database: &str,
    oid: i64,
    session: Option<&CassieSession>,
) -> Option<String> {
    for collection in catalog.list_collections_canonical() {
        if !relation_belongs_to_database(&collection.name, current_database)
            || session.is_some_and(|session| {
                !crate::app::relation_readable(catalog, current_database, session, &collection.name)
            })
        {
            continue;
        }
        let constraints = catalog.get_constraints(&collection.name);
        for constraint in &constraints {
            for kind in [
                ConstraintKind::PrimaryKey,
                ConstraintKind::Unique,
                ConstraintKind::Check,
                ConstraintKind::ForeignKey,
            ] {
                let Some(name) =
                    constraint_kind_name(&constraints, &collection.name, constraint, kind)
                else {
                    continue;
                };
                let members = constraint_members(&constraints, &collection.name, kind, &name);
                if constraint_row_oid(&collection.name, &members, &name, kind.code()) == oid {
                    return render_constraint_definition(
                        &constraints,
                        &collection.name,
                        kind,
                        &name,
                    );
                }
            }
            if constraint.not_null {
                let name = not_null_constraint_name(&collection.name, constraint);
                if constraint_row_oid(&collection.name, &[constraint], &name, "n") == oid {
                    return Some(format!(
                        "NOT NULL {}",
                        format_constraint_identifier(&constraint.field)
                    ));
                }
            }
        }
    }
    domain_types(catalog, Some(current_database))
        .iter()
        .find_map(|domain| {
            domain.checks.iter().find_map(|check| {
                (super::virtual_views_pg::constraint_oid(&domain.name, &check.name) == oid)
                    .then(|| format!("CHECK ({})", check.sql))
            })
        })
}

/// Whether the UNIQUE flag of a column belongs to a constraint of its own. Earlier
/// versions kept the flag of a UNIQUE that repeats the primary key's columns in
/// the key's order, without a name of its own. It is the key itself, as
/// PostgreSQL merges the two. Any other one is listed, also when it shares
/// columns with the key.
fn lists_unique(
    constraints: &[FieldConstraint],
    collection: &str,
    constraint: &FieldConstraint,
) -> bool {
    let has_own_name =
        constraint.unique_name.is_some() && constraint.unique_name != constraint.primary_key_name;
    if !constraint.unique || !constraint.primary_key || has_own_name {
        return constraint.unique;
    }
    let name = pg_constraint_name(collection, constraint, ConstraintKind::Unique);
    let unique = columns_in_key_order(
        constraints.iter().filter(|other| {
            other.unique && pg_constraint_name(collection, other, ConstraintKind::Unique) == name
        }),
        |member| member.unique_ordinal,
    );
    let primary_key = columns_in_key_order(
        constraints.iter().filter(|other| other.primary_key),
        |member| member.primary_key_ordinal,
    );
    unique != primary_key
}

fn columns_in_key_order<'a>(
    members: impl Iterator<Item = &'a FieldConstraint>,
    ordinal: impl Fn(&FieldConstraint) -> Option<u32>,
) -> Vec<&'a str> {
    let mut members = members.collect::<Vec<_>>();
    members.sort_by_key(|member| ordinal(member));
    members
        .into_iter()
        .map(|member| member.field.as_str())
        .collect()
}

fn constraint_kind_name(
    constraints: &[FieldConstraint],
    collection: &str,
    constraint: &FieldConstraint,
    kind: ConstraintKind,
) -> Option<String> {
    match kind {
        ConstraintKind::PrimaryKey => constraint
            .primary_key
            .then(|| pg_constraint_name(collection, constraint, ConstraintKind::PrimaryKey)),
        ConstraintKind::Unique => lists_unique(constraints, collection, constraint)
            .then(|| pg_constraint_name(collection, constraint, ConstraintKind::Unique)),
        ConstraintKind::Check => constraint
            .check
            .as_ref()
            .map(|_| pg_constraint_name(collection, constraint, ConstraintKind::Check)),
        ConstraintKind::ForeignKey => constraint
            .references_table
            .as_ref()
            .zip(constraint.references_field.as_ref())
            .map(|_| pg_constraint_name(collection, constraint, ConstraintKind::ForeignKey)),
    }
}

fn render_constraint_definition(
    constraints: &[FieldConstraint],
    collection: &str,
    kind: ConstraintKind,
    name: &str,
) -> Option<String> {
    let members = constraint_members(constraints, collection, kind, name);
    let fields = members
        .iter()
        .map(|constraint| format_constraint_identifier(&constraint.field))
        .collect::<Vec<_>>();
    let fields = fields
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match kind {
        ConstraintKind::PrimaryKey => Some(format!("PRIMARY KEY ({fields})")),
        ConstraintKind::Unique => Some(format!("UNIQUE ({fields})")),
        ConstraintKind::Check => members.first().and_then(|constraint| {
            constraint.check.as_ref().map(|check| {
                let operator = match check.operator {
                    crate::catalog::ConstraintOperator::Eq => "=",
                    crate::catalog::ConstraintOperator::NotEq => "<>",
                    crate::catalog::ConstraintOperator::Lt => "<",
                    crate::catalog::ConstraintOperator::Lte => "<=",
                    crate::catalog::ConstraintOperator::Gt => ">",
                    crate::catalog::ConstraintOperator::Gte => ">=",
                    crate::catalog::ConstraintOperator::Like => "LIKE",
                    crate::catalog::ConstraintOperator::IsDistinctFrom => "IS DISTINCT FROM",
                    crate::catalog::ConstraintOperator::IsNotDistinctFrom => "IS NOT DISTINCT FROM",
                };
                let field = format_constraint_identifier(&check.field);
                let field = check.field_cast.as_ref().map_or(field.clone(), |cast| {
                    format!("({field})::{}", constraint_type_sql(cast))
                });
                let value = check.value_cast.as_ref().map_or_else(
                    || constraint_value_sql(&check.value),
                    |cast| {
                        format!(
                            "{}::{}",
                            constraint_value_sql(&check.value),
                            constraint_type_sql(cast)
                        )
                    },
                );
                format!("CHECK (({field} {operator} {value}))")
            })
        }),
        ConstraintKind::ForeignKey => members.first().and_then(|constraint| {
            Some(format!(
                "FOREIGN KEY ({fields}) REFERENCES {}({}){}",
                format_constraint_identifier(&local_name(constraint.references_table.as_deref()?)),
                members
                    .iter()
                    .filter_map(|member| member.references_field.as_deref())
                    .map(format_constraint_identifier)
                    .collect::<Vec<_>>()
                    .join(", "),
                referential_actions(constraint)
            ))
        }),
    }
}

fn format_constraint_identifier(name: &str) -> String {
    let bare = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '_'
                || character == '$'
        });
    if bare {
        name.to_owned()
    } else {
        cassie_catalog::object_identity::quote_identifier(name)
    }
}

fn constraint_type_sql(data_type: &DataType) -> String {
    match data_type {
        DataType::SmallInt => "smallint".to_owned(),
        DataType::Int => "integer".to_owned(),
        DataType::BigInt => "bigint".to_owned(),
        DataType::Float => "double precision".to_owned(),
        DataType::Text => "text".to_owned(),
        _ => data_type.type_name(),
    }
}

/// The `ON UPDATE` and `ON DELETE` clauses of a foreign key, `NO ACTION` omitted.
fn referential_actions(constraint: &FieldConstraint) -> String {
    let mut clauses = String::new();
    for (event, action) in [
        ("UPDATE", &constraint.foreign_key_on_update),
        ("DELETE", &constraint.foreign_key_on_delete),
    ] {
        let action = action
            .as_deref()
            .filter(|action| !action.eq_ignore_ascii_case("NO ACTION"));
        if let Some(action) = action {
            clauses.extend([" ON ", event, " ", action]);
        }
    }
    clauses
}

fn constraint_value_sql(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "NULL".to_owned(),
        serde_json::Value::Bool(value) => value.to_string(),
        serde_json::Value::Number(value) => value.to_string(),
        serde_json::Value::String(value) => format!("'{}'", value.replace('\'', "''")),
        value => value.to_string(),
    }
}

fn push_table_constraint(
    rows: &mut Vec<VirtualRow>,
    seen: &mut BTreeSet<(String, String, String)>,
    collection: &str,
    constraint_name: &str,
    constraint_type: &str,
) {
    if seen.insert((
        collection.to_string(),
        constraint_name.to_string(),
        constraint_type.to_string(),
    )) {
        rows.push(vec![
            string("table_schema", relation_schema_name(collection)),
            string("table_name", local_name(collection)),
            string("constraint_name", constraint_name),
            string("constraint_type", constraint_type),
        ]);
    }
}

fn key_column_usage_row(
    collection: &str,
    field: &str,
    constraint_name: &str,
    ordinal_position: u32,
    unique_position: Option<u32>,
) -> VirtualRow {
    vec![
        string("table_schema", relation_schema_name(collection)),
        string("table_name", local_name(collection)),
        string("column_name", field),
        string("constraint_name", constraint_name),
        int_value("ordinal_position", i64::from(ordinal_position)),
        (
            "position_in_unique_constraint".into(),
            unique_position.map_or(Value::Null, |value| Value::Int64(i64::from(value))),
        ),
    ]
}

fn pg_constraint_row(
    numbers: &ColumnNumbers<'_>,
    collection: &str,
    constraint_name: &str,
    constraint_type: &str,
    members: &[&FieldConstraint],
) -> VirtualRow {
    let catalog = numbers.catalog();
    let referenced_table = members
        .first()
        .filter(|_| constraint_type == "f")
        .and_then(|constraint| constraint.references_table.as_deref());
    let index = if matches!(constraint_type, "p" | "u") {
        catalog
            .get_index(collection, constraint_name)
            .map_or(0, |index| super::virtual_views_pg::index_oid(&index))
    } else {
        0
    };
    let namespace = crate::catalog::RelationId::parse_canonical(collection).map_or_else(
        || relation_schema_name(collection),
        |relation| crate::catalog::canonical_schema_name(&relation.database, &relation.schema),
    );
    constraint_cells(&ConstraintCells {
        oid: constraint_row_oid(collection, members, constraint_name, constraint_type),
        name: constraint_name,
        kind: constraint_type,
        relation: super::virtual_views_pg::relation_oid(catalog, collection),
        domain: 0,
        index,
        namespace: super::virtual_views_pg::namespace_oid(catalog, &namespace),
        key: members
            .iter()
            .map(|constraint| field_number(numbers, collection, &constraint.field))
            .collect(),
        referenced: referenced_table.map_or(0, |table| {
            super::virtual_views_pg::relation_oid(catalog, table)
        }),
        referenced_key: referenced_table.and_then(|table| {
            members
                .iter()
                .map(|constraint| {
                    let field = constraint.references_field.as_deref()?;
                    field_number(numbers, table, field)
                })
                .collect()
        }),
        validated: true,
    })
}

fn constraint_row_oid(
    collection: &str,
    members: &[&FieldConstraint],
    name: &str,
    constraint_type: &str,
) -> i64 {
    members
        .first()
        .and_then(|constraint| match constraint_type {
            "p" => constraint.primary_key_oid,
            "u" => constraint.unique_oid,
            "c" => constraint.check_oid,
            "f" => constraint.foreign_key_oid,
            "n" => constraint.not_null_oid,
            _ => None,
        })
        .map_or_else(
            || super::virtual_views_pg::constraint_oid(collection, name),
            i64::from,
        )
}

/// The values of one `pg_constraint` row.
struct ConstraintCells<'a> {
    oid: i64,
    name: &'a str,
    kind: &'a str,
    relation: i64,
    domain: i64,
    index: i64,
    namespace: i64,
    key: Option<Vec<i64>>,
    referenced: i64,
    referenced_key: Option<Vec<i64>>,
    validated: bool,
}

fn constraint_cells(cells: &ConstraintCells<'_>) -> VirtualRow {
    vec![
        int_value("oid", cells.oid),
        string("conname", cells.name),
        int_value("conrelid", cells.relation),
        int_value("conrelid_oid", cells.relation),
        string("contype", cells.kind),
        int_value("conindid", cells.index),
        int_value("conindid_oid", cells.index),
        int_value("connamespace", cells.namespace),
        int_value("connamespace_oid", cells.namespace),
        key_value("conkey", cells.key.as_deref()),
        int_value("confrelid", cells.referenced),
        int_value("confrelid_oid", cells.referenced),
        key_value("confkey", cells.referenced_key.as_deref()),
        bool_value("conenforced", true),
        bool_value("convalidated", cells.validated),
        bool_value("condeferrable", false),
        bool_value("condeferred", false),
        int_value("conparentid", 0),
        bool_value("conperiod", false),
        int_value("contypid", cells.domain),
        bool_value("connoinherit", false),
        bool_value("conislocal", true),
        int_value("coninhcount", 0),
    ]
}

fn key_array(name: &str) -> (String, DataType) {
    (
        name.to_string(),
        DataType::Array(Box::new(DataType::SmallInt)),
    )
}

/// A `smallint[]` of column numbers; `NULL` when the constraint has none.
fn key_value(name: &str, key: Option<&[i64]>) -> (ColumnName, Value) {
    let value = key
        .and_then(|key| {
            SqlArray::from_elements(key.iter().copied().map(Value::Int64).collect()).ok()
        })
        .map_or(Value::Null, Value::Array);
    (name.to_string().into(), value)
}

fn not_null_constraint_name(collection: &str, constraint: &FieldConstraint) -> String {
    constraint
        .not_null_name
        .clone()
        .unwrap_or_else(|| format!("{}_{}_not_null", local_name(collection), constraint.field))
}

/// The number of the column that `field` names: the one stored exactly so,
/// else the one it refers to as an identifier.
fn field_number(numbers: &ColumnNumbers<'_>, collection: &str, field: &str) -> Option<i64> {
    numbers
        .find(collection, |candidate| candidate == field)
        .or_else(|| {
            numbers.find(collection, |candidate| {
                crate::sql::ColumnIdentifierPath::reference_matches_stored(field, candidate)
            })
        })
}

#[derive(Clone, Copy)]
enum ConstraintKind {
    PrimaryKey,
    Unique,
    Check,
    ForeignKey,
}

impl ConstraintKind {
    const fn code(self) -> &'static str {
        match self {
            Self::PrimaryKey => "p",
            Self::Unique => "u",
            Self::Check => "c",
            Self::ForeignKey => "f",
        }
    }
}

fn constraint_name(collection: &str, constraint: &FieldConstraint, kind: ConstraintKind) -> String {
    match kind {
        ConstraintKind::PrimaryKey => constraint
            .primary_key_name
            .clone()
            .unwrap_or_else(|| fallback_constraint_name(collection, constraint, "PRIMARY KEY")),
        ConstraintKind::Unique => constraint
            .unique_name
            .clone()
            .unwrap_or_else(|| fallback_constraint_name(collection, constraint, "UNIQUE")),
        ConstraintKind::Check => constraint
            .check_name
            .clone()
            .unwrap_or_else(|| fallback_constraint_name(collection, constraint, "CHECK")),
        ConstraintKind::ForeignKey => constraint
            .foreign_key_name
            .clone()
            .unwrap_or_else(|| fallback_constraint_name(collection, constraint, "FOREIGN KEY")),
    }
}

fn pg_constraint_name(
    collection: &str,
    constraint: &FieldConstraint,
    kind: ConstraintKind,
) -> String {
    match kind {
        ConstraintKind::PrimaryKey => constraint
            .primary_key_name
            .clone()
            .or_else(|| constraint.constraint_index_name.as_deref().map(local_name))
            .unwrap_or_else(|| format!("{}_pkey", local_name(collection))),
        ConstraintKind::Unique => constraint
            .unique_name
            .clone()
            .or_else(|| constraint.constraint_index_name.as_deref().map(local_name))
            .unwrap_or_else(|| {
                crate::catalog::generated_constraint_name(collection, &constraint.field, "UNIQUE")
            }),
        ConstraintKind::Check | ConstraintKind::ForeignKey => {
            constraint_name(collection, constraint, kind)
        }
    }
}

fn fallback_constraint_name(collection: &str, constraint: &FieldConstraint, kind: &str) -> String {
    crate::catalog::generated_constraint_name(collection, &constraint.field, kind)
}

fn referenced_unique_constraint_name(catalog: &Catalog, constraint: &FieldConstraint) -> String {
    let Some(table) = constraint.references_table.as_deref() else {
        return String::new();
    };
    let Some(field) = constraint.references_field.as_deref() else {
        return String::new();
    };

    let candidates = catalog.get_constraints(table);
    // As in `field_number`: a column stored exactly so is the only one named.
    let exact = candidates.iter().any(|candidate| candidate.field == field);
    let names = |stored: &str| {
        if exact {
            stored == field
        } else {
            crate::sql::ColumnIdentifierPath::reference_matches_stored(field, stored)
        }
    };
    for candidate in &candidates {
        if names(&candidate.field)
            && candidate.primary_key
            && !crate::catalog::is_composite_primary_key_member(candidate, &candidates)
        {
            return constraint_name(table, candidate, ConstraintKind::PrimaryKey);
        }
    }
    for candidate in &candidates {
        if names(&candidate.field)
            && candidate.unique
            && !crate::catalog::is_composite_unique_member(candidate, &candidates)
        {
            return constraint_name(table, candidate, ConstraintKind::Unique);
        }
    }
    for index in catalog.list_indexes(table) {
        if index.unique && index.kind == IndexKind::Scalar {
            let fields = index.normalized_fields();
            if fields.len() == 1 && names(&fields[0]) {
                return index.name;
            }
        }
    }

    crate::catalog::generated_constraint_name(table, field, "PRIMARY KEY")
}

fn text(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Text)
}

fn int(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Int)
}

fn string(name: &str, value: impl Into<String>) -> (ColumnName, Value) {
    (name.to_string().into(), Value::String(value.into()))
}

fn int_value(name: &str, value: i64) -> (ColumnName, Value) {
    (name.to_string().into(), Value::Int64(value))
}

fn bool(name: &str) -> (String, DataType) {
    (name.to_string(), DataType::Boolean)
}

fn bool_value(name: &str, value: bool) -> (ColumnName, Value) {
    (name.to_string().into(), Value::Bool(value))
}

fn row_sort_key(row: &VirtualRow) -> String {
    row.iter()
        .map(|(_, value)| match value {
            Value::String(value) => value.clone(),
            Value::Int64(value) => value.to_string(),
            Value::Null => String::new(),
            Value::Bool(value) => value.to_string(),
            Value::Float64(value) => value.to_string(),
            Value::Vector(value) => format!("{:?}", value.values),
            Value::Json(value) => value.to_string(),
            Value::Array(value) => value.to_storage_json().to_string(),
            Value::Typed(value) => value.text(),
        })
        .collect::<Vec<_>>()
        .join("|")
}
