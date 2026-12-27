//! The columns of the catalog views that depend on what the catalog holds, and the
//! views that are made from the rows of others.
use cassie_core::catalog::foreign_key::ForeignKeyTiming;
use std::collections::{HashMap, HashSet};

use cassie_catalog::builtin_identity::{builtin_identities, builtin_type_io};
use cassie_catalog::virtual_views::completion;
pub(super) use cassie_catalog::virtual_views::completion::complete_schema;
use cassie_catalog::virtual_views::{keywords, statistics};
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;

use super::virtual_views_pg::{self, column_numbers::ColumnNumbers};
use super::{
    int_value, optional_i64, optional_string, string, text, view_updates,
    virtual_views_constraints, VirtualRow,
};
use crate::app::CassieSession;
use crate::catalog::{
    local_name, relation_belongs_to_database, relation_schema_name, Catalog, SequenceMeta,
};
use crate::types::{DataType, Value};

const CONSTRAINT_COLUMNS: &str = "information_schema.constraint_column_usage";
const REWRITE: &str = "pg_catalog.pg_rewrite";
const USER: &str = "pg_catalog.pg_user";
/// PostgreSQL's limit for the length of a value in bytes, when a type has none.
const UNLIMITED_OCTETS: i64 = 1 << 30;

/// The columns of a view that this module makes.
pub(super) fn schema(name: &str) -> Option<Vec<(String, DataType)>> {
    match name {
        CONSTRAINT_COLUMNS => Some(
            [
                "table_catalog",
                "table_schema",
                "table_name",
                "column_name",
                "constraint_catalog",
                "constraint_schema",
                "constraint_name",
            ]
            .map(text)
            .to_vec(),
        ),
        REWRITE => Some(statistics::rewrite_schema()),
        USER => Some(virtual_views_pg::account_catalogs::user_schema()),
        keywords::RELATION => Some(keywords::schema()),
        _ => statistics::schema(name),
    }
}

/// One read of a catalog view.
pub(super) struct View<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) midge: &'a Midge,
    pub(super) name: &'a str,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) database: Option<&'a str>,
}

type Rows = Result<Vec<VirtualRow>, CassieError>;

impl View<'_> {
    /// The rows of a view that this module makes.
    pub(super) fn rows(&self) -> Option<Rows> {
        if let Some(tables) = statistics::tables(self.name) {
            return Some(Ok(match tables {
                statistics::Tables::User => self.table_statistics(),
                statistics::Tables::System => Vec::new(),
            }));
        }
        Some(match self.name {
            CONSTRAINT_COLUMNS => self.constraint_columns(),
            REWRITE => Ok(self.rewrite_rules()),
            USER => Ok(virtual_views_pg::account_catalogs::user_rows(self.catalog)),
            keywords::RELATION => Ok(keywords::rows()),
            // Cassie takes no locks that a session could see here.
            "pg_catalog.pg_locks" => Ok(Vec::new()),
            "pg_catalog.pg_stat_database" => Ok(self.database_statistics()),
            _ => return None,
        })
    }

    /// Adds the columns that the builder of the rows leaves out.
    pub(super) fn complete(&self, mut rows: Vec<VirtualRow>) -> Vec<VirtualRow> {
        match self.name {
            "information_schema.columns" => self.describe_columns(&mut rows),
            "information_schema.table_constraints" => self.describe_constraints(&mut rows),
            "information_schema.tables" | "information_schema.views" => {
                self.describe_updates(&mut rows);
            }
            "pg_catalog.pg_am" => each(&mut rows, |row| {
                let handler = match integer(row, "oid") {
                    2 => 3,
                    403 => 330,
                    405 => 331,
                    2742 => 333,
                    _ => 0,
                };
                row.push(int_value("amhandler", handler));
            }),
            "pg_catalog.pg_attrdef" => each(&mut rows, |row| {
                let relation = integer(row, "adrelid").to_string();
                let number = integer(row, "adnum").to_string();
                let oid = virtual_views_pg::constraint_oid(&relation, &number);
                row.push(int_value("oid", oid));
            }),
            "pg_catalog.pg_attribute" => self.describe_attributes(&mut rows),
            "pg_catalog.pg_class" => self.describe_relations(&mut rows),
            "pg_catalog.pg_collation" => each(&mut rows, |row| {
                let locale = match string_of(row, "collname") {
                    Some("default") | None => None,
                    Some(name) => Some(name.to_owned()),
                };
                row.push(optional_string("collcollate", locale.clone()));
                row.push(optional_string("collctype", locale));
            }),
            "pg_catalog.pg_constraint" => self.describe_foreign_keys(&mut rows),
            "pg_catalog.pg_index" => self.describe_indexes(&mut rows),
            "pg_catalog.pg_language" => each(&mut rows, |row| {
                let is_trusted = string_of(row, "lanname") == Some("sql");
                row.push(super::bool_value("lanpltrusted", is_trusted));
            }),
            "pg_catalog.pg_type" => describe_types(&mut rows),
            _ => {}
        }
        completion::complete_rows(self.name, rows, self.database)
    }

    fn holds(&self, relation: &str) -> bool {
        self.database
            .is_none_or(|database| relation_belongs_to_database(relation, database))
    }

    /// The canonical names of the tables and views by schema and name.
    fn relations(&self) -> HashMap<(String, String), String> {
        let tables = self
            .catalog
            .list_collections_canonical()
            .into_iter()
            .map(|table| table.name);
        let views = self.catalog.list_views().into_iter().map(|view| view.name);
        tables
            .chain(views)
            .filter(|name| self.holds(name))
            .map(|name| {
                let key = (relation_schema_name(&name), local_name(&name).clone());
                (key, name)
            })
            .collect()
    }

    fn describe_columns(&self, rows: &mut [VirtualRow]) {
        let relations = self.relations();
        let sequences = self
            .catalog
            .list_sequences()
            .into_iter()
            .filter_map(|sequence| {
                let owner = sequence.owned_by.clone()?;
                Some(((owner.table, owner.column), sequence))
            })
            .collect::<HashMap<_, _>>();
        let mut updatable = HashMap::new();
        let mut constraints = HashMap::new();
        for row in rows {
            let Some(relation) = relation_of(row).and_then(|key| relations.get(&key)) else {
                continue;
            };
            let column = string_of(row, "column_name").unwrap_or_default().to_owned();
            let ordinal = integer(row, "ordinal_position");
            let view = self.catalog.get_view(relation);
            let field_type = match &view {
                Some(view) => field_type(&view.schema.fields, &column, |field| {
                    (&field.name, &field.data_type)
                }),
                None => self
                    .catalog
                    .get_schema(relation)
                    .and_then(|schema| declared_type(&schema, &column)),
            };
            let sequence = if string_of(row, "is_identity") == Some("YES") {
                sequences.get(&(relation.clone(), column.clone()))
            } else {
                None
            };
            let is_updatable = view.is_none()
                || updatable
                    .entry(relation.clone())
                    .or_insert_with(|| view_updates::columns(self.catalog, relation))
                    .as_ref()
                    .is_some_and(|columns| {
                        usize::try_from(ordinal - 1)
                            .ok()
                            .and_then(|index| columns.get(index))
                            .copied()
                            .unwrap_or(false)
                    });
            describe_column(row, field_type.as_ref(), self.database);
            describe_identity(row, sequence);
            let constraints = constraints
                .entry(relation.clone())
                .or_insert_with(|| self.catalog.get_constraints(relation));
            let expression = constraints
                .iter()
                .find(|constraint| constraint.field == column && constraint.generated.is_some())
                .and_then(|constraint| {
                    virtual_views_pg::constraint_default_expression(
                        constraint,
                        field_type.as_ref()?,
                    )
                });
            row.push(optional_string("generation_expression", expression));
            row.push(string("dtd_identifier", ordinal.to_string()));
            row.push(yes_or_no("is_updatable", is_updatable));
        }
    }

    fn describe_constraints(&self, rows: &mut [VirtualRow]) {
        let relations = self.relations();
        for row in rows {
            let timing = relation_of(row)
                .and_then(|key| relations.get(&key))
                .zip(string_of(row, "constraint_name"))
                .and_then(|(relation, name)| {
                    let constraints = self.catalog.get_constraints(relation).into_iter();
                    constraints
                        .filter(|constraint| constraint.references_table.is_some())
                        .find(|key| key.foreign_key_constraint_name(relation) == name)
                })
                .map_or_else(ForeignKeyTiming::default, |key| key.foreign_key_timing());
            row.push(yes_or_no(
                "is_deferrable",
                timing != ForeignKeyTiming::NotDeferrable,
            ));
            row.push(yes_or_no(
                "initially_deferred",
                timing == ForeignKeyTiming::InitiallyDeferred,
            ));
            let distinct = (string_of(row, "constraint_type") == Some("UNIQUE")).then(|| {
                let index = relation_of(row)
                    .and_then(|key| relations.get(&key))
                    .zip(string_of(row, "constraint_name"))
                    .and_then(|(relation, name)| self.catalog.get_index(relation, name));
                if index.is_some_and(|index| index.nulls_not_distinct()) {
                    "NO"
                } else {
                    "YES"
                }
            });
            row.push(optional_string(
                "nulls_distinct",
                distinct.map(str::to_owned),
            ));
        }
    }

    /// Whether a view passes writes on follows from its query, as in PostgreSQL.
    fn describe_updates(&self, rows: &mut [VirtualRow]) {
        let relations = self.relations();
        for row in rows {
            let is_table = matches!(
                string_of(row, "table_type"),
                Some("BASE TABLE" | "LOCAL TEMPORARY")
            );
            let is_updatable = is_table
                || relation_of(row)
                    .and_then(|key| relations.get(&key))
                    .and_then(|name| view_updates::columns(self.catalog, name))
                    .is_some_and(|columns| columns.contains(&true));
            row.push(yes_or_no("is_updatable", is_updatable));
            row.push(yes_or_no("is_insertable_into", is_updatable));
        }
    }

    fn describe_attributes(&self, rows: &mut [VirtualRow]) {
        let mut types = HashMap::new();
        for row in virtual_views_pg::pg_type(self.catalog, self.database) {
            let layout = TypeLayout {
                length: integer(&row, "typlen"),
                is_by_value: matches!(value(&row, "typbyval"), Some(Value::Bool(true))),
                alignment: string_of(&row, "typalign").unwrap_or("i").to_owned(),
                is_array: string_of(&row, "typcategory") == Some("A"),
            };
            types.insert(integer(&row, "oid"), layout);
        }
        let dropped = TypeLayout {
            length: 0,
            is_by_value: false,
            alignment: "i".to_owned(),
            is_array: false,
        };
        for row in rows {
            let layout = types.get(&integer(row, "atttypid")).unwrap_or(&dropped);
            row.push(int_value("attlen", layout.length));
            row.push(int_value("attndims", i64::from(layout.is_array)));
            row.push(super::bool_value("attbyval", layout.is_by_value));
            row.push(string("attalign", layout.alignment.clone()));
        }
    }

    fn describe_relations(&self, rows: &mut [VirtualRow]) {
        let catalog = self.catalog;
        let mut counts = HashMap::new();
        for collection in catalog.list_collections_canonical() {
            if let Some(schema) = catalog.get_schema(&collection.name) {
                let oid = virtual_views_pg::relation_oid(catalog, &collection.name);
                counts.insert(oid, schema.fields.len());
            }
        }
        for view in catalog.list_views() {
            let oid = virtual_views_pg::relation_oid(catalog, &view.name);
            counts.insert(oid, view.schema.fields.len());
        }
        for index in virtual_views_pg::sorted_indexes(catalog) {
            let count = virtual_views_pg::index_attribute_count(&index);
            counts.insert(virtual_views_pg::index_oid(&index), count);
        }
        for row in rows {
            let count = if string_of(row, "relkind") == Some("S") {
                // `last_value`, `log_cnt` and `is_called`.
                Some(3)
            } else {
                counts.get(&integer(row, "oid")).copied()
            };
            row.push(optional_i64(
                "relnatts",
                count.and_then(|count| i64::try_from(count).ok()),
            ));
        }
    }

    fn describe_foreign_keys(&self, rows: &mut [VirtualRow]) {
        let mut actions = HashMap::new();
        for table in self.catalog.list_collections_canonical() {
            if !self.holds(&table.name) {
                continue;
            }
            let oid = virtual_views_pg::relation_oid(self.catalog, &table.name);
            for constraint in self.catalog.get_constraints(&table.name) {
                if constraint.references_table.is_some() {
                    let name =
                        virtual_views_constraints::foreign_key_name(&table.name, &constraint);
                    let codes = (
                        action_code(constraint.foreign_key_on_update.as_deref()),
                        action_code(constraint.foreign_key_on_delete.as_deref()),
                    );
                    actions.insert((oid, name), codes);
                }
            }
        }
        for row in rows {
            let is_foreign_key = string_of(row, "contype") == Some("f");
            let codes = string_of(row, "conname")
                .filter(|_| is_foreign_key)
                .and_then(|name| actions.get(&(integer(row, "conrelid"), name.to_owned())));
            let absent = if is_foreign_key { "a" } else { " " };
            let (update, delete) = codes.map_or((absent, absent), |codes| *codes);
            row.push(string("confupdtype", update));
            row.push(string("confdeltype", delete));
            row.push(string(
                "confmatchtype",
                if is_foreign_key { "s" } else { " " },
            ));
        }
    }

    fn describe_indexes(&self, rows: &mut [VirtualRow]) {
        let catalog = self.catalog;
        let mut classes = HashMap::new();
        for index in virtual_views_pg::sorted_indexes(catalog) {
            let schema = catalog.get_schema(&index.collection);
            let types = index.normalized_fields().into_iter().map(|field| {
                schema
                    .as_ref()
                    .and_then(|schema| declared_type(schema, &field))
            });
            let types = types
                .chain(index.normalized_expressions().iter().map(|_| None))
                .collect::<Vec<_>>();
            let listed = |identity: &dyn Fn(&DataType) -> i64| {
                types
                    .iter()
                    .map(|data_type| data_type.as_ref().map_or(0, identity).to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let method = index.access_method();
            let class = listed(&|data_type| operator_class(method, data_type));
            let collation = listed(&virtual_views_pg::collation::type_oid);
            classes.insert(virtual_views_pg::index_oid(&index), (class, collation));
        }
        for row in rows {
            let (class, collation) = classes
                .get(&integer(row, "indexrelid"))
                .cloned()
                .unwrap_or_default();
            row.push(string("indclass", class));
            row.push(string("indcollation", collation));
        }
    }

    fn table_statistics(&self) -> Vec<VirtualRow> {
        let schemas = virtual_views_pg::pg_namespace(self.catalog, self.database)
            .iter()
            .map(|row| {
                let name = string_of(row, "nspname").unwrap_or_default();
                (integer(row, "oid"), name.to_owned())
            })
            .collect::<HashMap<_, _>>();
        virtual_views_pg::pg_class(self.catalog, self.database)
            .iter()
            .filter(|row| matches!(string_of(row, "relkind"), Some("r" | "m")))
            .map(|row| {
                vec![
                    int_value("relid", integer(row, "oid")),
                    optional_string(
                        "schemaname",
                        schemas.get(&integer(row, "relnamespace")).cloned(),
                    ),
                    string("relname", string_of(row, "relname").unwrap_or_default()),
                ]
            })
            .collect()
    }

    fn database_statistics(&self) -> Vec<VirtualRow> {
        virtual_views_pg::account_catalogs::database_rows(self.catalog)
            .iter()
            .map(|row| {
                vec![
                    int_value("datid", integer(row, "oid")),
                    string("datname", string_of(row, "datname").unwrap_or_default()),
                ]
            })
            .collect()
    }

    /// PostgreSQL keeps the query of a view as its `_RETURN` rule.
    fn rewrite_rules(&self) -> Vec<VirtualRow> {
        self.catalog
            .list_views()
            .into_iter()
            .filter(|view| self.holds(&view.name))
            .map(|view| {
                let oid = super::virtual_views_view_dependencies::rewrite_rule_oid(&view);
                let relation = virtual_views_pg::relation_oid(self.catalog, &view.name);
                vec![
                    int_value("oid", oid),
                    string("rulename", "_RETURN"),
                    int_value("ev_class", relation),
                    string("ev_type", "1"),
                    string("ev_enabled", "O"),
                    super::bool_value("is_instead", true),
                ]
            })
            .collect()
    }

    /// The columns that a constraint depends on; those of a foreign key are the ones
    /// it refers to. Only the owner of a table sees them.
    fn constraint_columns(&self) -> Rows {
        if self
            .session
            .is_some_and(|session| crate::app::session_is_unprivileged(self.catalog, session))
        {
            return Ok(Vec::new());
        }
        let numbers = ColumnNumbers::load(self.catalog, self.midge, self.database)?;
        let mut columns = HashMap::new();
        for table in self.catalog.list_collections_canonical() {
            if !self.holds(&table.name) {
                continue;
            }
            let oid = virtual_views_pg::relation_oid(self.catalog, &table.name);
            let schema = self.catalog.get_schema(&table.name);
            for field in schema.into_iter().flat_map(|schema| schema.fields) {
                if let Some(number) = numbers.find(&table.name, |name| name == field.name) {
                    columns.insert((oid, number), (table.name.clone(), field.name));
                }
            }
        }
        let database = self.database.unwrap_or("postgres");
        let mut rows = Vec::new();
        for constraint in virtual_views_constraints::pg_constraint(&numbers, self.database) {
            let (relation, key) = if string_of(&constraint, "contype") == Some("f") {
                ("confrelid", "confkey")
            } else {
                ("conrelid", "conkey")
            };
            let relation = integer(&constraint, relation);
            let Some(Value::Array(key)) = value(&constraint, key) else {
                continue;
            };
            let schema = columns
                .values()
                .find(|(table, _)| {
                    virtual_views_pg::relation_oid(self.catalog, table)
                        == integer(&constraint, "conrelid")
                })
                .map(|(table, _)| relation_schema_name(table));
            let mut seen = HashSet::new();
            for number in key.elements() {
                let Value::Int64(number) = number else {
                    continue;
                };
                let Some((table, column)) = columns
                    .get(&(relation, *number))
                    .filter(|_| seen.insert(*number))
                else {
                    continue;
                };
                rows.push(vec![
                    string("table_catalog", database),
                    string("table_schema", relation_schema_name(table)),
                    string("table_name", local_name(table)),
                    string("column_name", column.clone()),
                    string("constraint_catalog", database),
                    optional_string("constraint_schema", schema.clone()),
                    string(
                        "constraint_name",
                        string_of(&constraint, "conname").unwrap_or_default(),
                    ),
                ]);
            }
        }
        Ok(rows)
    }
}

struct TypeLayout {
    length: i64,
    is_by_value: bool,
    alignment: String,
    is_array: bool,
}

fn each(rows: &mut [VirtualRow], describe: impl Fn(&mut VirtualRow)) {
    rows.iter_mut().for_each(describe);
}

fn value<'a>(row: &'a VirtualRow, name: &str) -> Option<&'a Value> {
    row.iter()
        .find(|(column, _)| *column == *name)
        .map(|(_, value)| value)
}

fn string_of<'a>(row: &'a VirtualRow, name: &str) -> Option<&'a str> {
    match value(row, name) {
        Some(Value::String(value)) => Some(value),
        _ => None,
    }
}

fn integer(row: &VirtualRow, name: &str) -> i64 {
    match value(row, name) {
        Some(Value::Int64(value)) => *value,
        _ => 0,
    }
}

fn relation_of(row: &VirtualRow) -> Option<(String, String)> {
    let schema = string_of(row, "table_schema")?;
    let name = string_of(row, "table_name")?;
    Some((schema.to_owned(), name.to_owned()))
}

fn yes_or_no(name: &str, value: bool) -> (crate::types::ColumnName, Value) {
    string(name, if value { "YES" } else { "NO" })
}

fn field_type<T>(
    fields: &[T],
    column: &str,
    read: impl Fn(&T) -> (&String, &DataType),
) -> Option<DataType> {
    fields
        .iter()
        .map(read)
        .find(|(name, _)| name.as_str() == column)
        .map(|(_, data_type)| data_type.clone())
}

/// The type that a column was declared with, which can be a domain.
pub(super) fn declared_type(
    schema: &cassie_catalog::CollectionSchema,
    column: &str,
) -> Option<DataType> {
    schema
        .fields
        .iter()
        .find(|field| crate::sql::ColumnIdentifierPath::same_stored_field(&field.name, column))
        .map(|field| {
            field
                .domain
                .clone()
                .map_or_else(|| field.data_type.clone(), DataType::Domain)
        })
}

fn describe_column(row: &mut VirtualRow, data_type: Option<&DataType>, database: Option<&str>) {
    let octets = data_type.and_then(|data_type| match data_type.flattened() {
        DataType::Char { length } | DataType::Varchar { length } => {
            // A character of UTF-8 has up to four bytes.
            Some(length.map_or(UNLIMITED_OCTETS, |length| i64::from(length) * 4))
        }
        DataType::Text => Some(UNLIMITED_OCTETS),
        _ => None,
    });
    let radix = match string_of(row, "data_type") {
        Some("smallint" | "integer" | "bigint" | "real" | "double precision") => Some(2),
        Some("numeric") => Some(10),
        _ => None,
    };
    let domain = data_type.and_then(DataType::domain);
    row.push(optional_i64("character_octet_length", octets));
    row.push(optional_i64("numeric_precision_radix", radix));
    row.push(optional_string(
        "domain_catalog",
        domain.map(|_| database.unwrap_or("postgres").to_owned()),
    ));
    row.push(optional_string(
        "domain_schema",
        domain.map(|domain| relation_schema_name(&domain.name)),
    ));
    row.push(optional_string(
        "domain_name",
        domain.map(|domain| local_name(&domain.name).clone()),
    ));
}

fn describe_identity(row: &mut VirtualRow, sequence: Option<&SequenceMeta>) {
    let number = |read: fn(&SequenceMeta) -> i64| sequence.map(|found| read(found).to_string());
    row.push(optional_string(
        "identity_start",
        number(|sequence| sequence.start_value),
    ));
    row.push(optional_string(
        "identity_increment",
        number(|sequence| sequence.increment_by),
    ));
    row.push(optional_string(
        "identity_maximum",
        number(|sequence| sequence.max_value),
    ));
    row.push(optional_string(
        "identity_minimum",
        number(|sequence| sequence.min_value),
    ));
    row.push(yes_or_no(
        "identity_cycle",
        sequence.is_some_and(|sequence| sequence.cycle),
    ));
}

/// `pg_constraint.confupdtype` and `confdeltype`.
fn action_code(action: Option<&str>) -> &'static str {
    match action.map(str::to_ascii_uppercase).as_deref() {
        Some("RESTRICT") => "r",
        Some("CASCADE") => "c",
        Some("SET NULL") => "n",
        Some("SET DEFAULT") => "d",
        _ => "a",
    }
}

/// PostgreSQL's default operator class for a type; 0 for another access method and
/// for a type whose class has no fixed identity.
fn operator_class(method: &str, data_type: &DataType) -> i64 {
    let position = match method {
        "btree" => 0,
        "hash" => 1,
        "gin" => 2,
        _ => return 0,
    };
    let classes: [i64; 3] = match data_type.type_oid() {
        16 => [10_003, 10_048, 0],
        17 => [10_006, 10_049, 0],
        19 => [10_028, 10_029, 0],
        20 => [3_124, 10_021, 0],
        21 => [1_979, 10_019, 0],
        23 => [1_978, 10_020, 0],
        // `varchar` uses the class of `text`.
        25 | 1043 => [3_126, 10_037, 0],
        26 => [1_981, 10_031, 0],
        700 => [10_012, 10_013, 0],
        701 => [3_123, 10_014, 0],
        1042 => [10_004, 10_005, 0],
        1082 => [3_122, 10_011, 0],
        1083 => [10_038, 10_039, 0],
        1114 => [3_128, 10_046, 0],
        1184 => [3_127, 10_040, 0],
        1186 => [10_022, 10_023, 0],
        1266 => [10_041, 10_042, 0],
        1700 => [3_125, 10_030, 0],
        2950 => [10_067, 10_068, 0],
        3220 => [10_069, 10_070, 0],
        3802 => [10_090, 10_091, 10_092],
        _ if matches!(data_type.flattened(), DataType::Array(_)) => [10_000, 10_001, 10_066],
        _ => [0; 3],
    };
    classes[position]
}

/// The functions of a type that a user defined are those of its kind.
fn describe_types(rows: &mut [VirtualRow]) {
    const COLUMNS: [&str; 8] = [
        "typinput",
        "typoutput",
        "typreceive",
        "typsend",
        "typmodin",
        "typmodout",
        "typanalyze",
        "typsubscript",
    ];
    let function = |name: &str| {
        builtin_identities()
            .procs_named(name)
            .next()
            .map_or(0, |found| found.oid)
    };
    for row in rows {
        let builtin = u32::try_from(integer(row, "oid"))
            .ok()
            .and_then(builtin_type_io);
        let named = |kind: &str| {
            [
                function(&format!("{kind}_in")),
                function(&format!("{kind}_out")),
                function(&format!("{kind}_recv")),
                function(&format!("{kind}_send")),
                0,
                0,
                0,
                0,
            ]
        };
        let (functions, storage) = match (builtin, string_of(row, "typtype")) {
            (Some(builtin), _) => (builtin.functions, builtin.storage),
            (None, Some("e")) => (named("enum"), 'p'),
            (None, Some("c")) => (named("record"), 'x'),
            (None, Some("d")) => {
                let base = u32::try_from(integer(row, "typbasetype"))
                    .ok()
                    .and_then(builtin_type_io);
                let mut functions = base.map_or([0; 8], |base| base.functions);
                functions[0] = function("domain_in");
                functions[2] = function("domain_recv");
                // A domain has no functions for a modifier or for subscripts.
                functions[4..].fill(0);
                (functions, base.map_or('x', |base| base.storage))
            }
            (None, _) if string_of(row, "typcategory") == Some("A") => {
                let mut functions = named("array");
                functions[6] = function("array_typanalyze");
                functions[7] = function("array_subscript_handler");
                (functions, 'x')
            }
            (None, _) => ([0; 8], 'x'),
        };
        for (column, oid) in COLUMNS.into_iter().zip(functions) {
            row.push(int_value(column, i64::from(oid)));
        }
        row.push(string("typstorage", storage.to_string()));
        row.push(super::bool_value(
            "typispreferred",
            builtin.is_some_and(|builtin| builtin.is_preferred),
        ));
    }
}
