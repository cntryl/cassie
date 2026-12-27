//! The columns of PostgreSQL's catalogs that have one value for every row here,
//! or none. The relations with their own contents declare the others.
use cassie_core::types::{DataType, ObjectIdKind, Value};

use super::VirtualRow;

/// The value of an added column.
#[derive(Clone, Copy)]
pub enum Fill {
    /// Not recorded, or without a value in PostgreSQL too.
    Null,
    Bool(bool),
    Int(i64),
    Text(&'static str),
    /// The name of the current database.
    Database,
    /// The value of another column of the row.
    Same(&'static str),
    /// Set from the catalog by the builder of the relation's rows.
    Derived,
}

type Column = (&'static str, u32, Fill);

const NAME: u32 = 19;
const CHAR: u32 = 18;
const BOOL: u32 = 16;
const SMALLINT: u32 = 21;
const INT: u32 = 23;
const REGPROC: u32 = 24;
const TEXT: u32 = 25;
const OID: u32 = 26;
const REAL: u32 = 700;
const SMALLINTS: u32 = 1005;
const TEXTS: u32 = 1009;
const OIDS: u32 = 1028;
/// `oidvector`; its text is the values with spaces between them.
const OID_VECTOR: u32 = 30;

const OWNER: i64 = super::pg::POSTGRES_ROLE_OID;

const RELATIONS: &[(&str, &[Column])] = &[
    (
        "information_schema.columns",
        &[
            ("table_catalog", TEXT, Fill::Database),
            ("character_octet_length", INT, Fill::Derived),
            ("numeric_precision_radix", INT, Fill::Derived),
            ("interval_type", TEXT, Fill::Null),
            ("interval_precision", INT, Fill::Null),
            ("character_set_catalog", TEXT, Fill::Null),
            ("character_set_schema", TEXT, Fill::Null),
            ("character_set_name", TEXT, Fill::Null),
            ("collation_catalog", TEXT, Fill::Null),
            ("collation_schema", TEXT, Fill::Null),
            ("collation_name", TEXT, Fill::Null),
            ("domain_catalog", TEXT, Fill::Derived),
            ("domain_schema", TEXT, Fill::Derived),
            ("domain_name", TEXT, Fill::Derived),
            ("scope_catalog", TEXT, Fill::Null),
            ("scope_schema", TEXT, Fill::Null),
            ("scope_name", TEXT, Fill::Null),
            ("maximum_cardinality", INT, Fill::Null),
            ("dtd_identifier", TEXT, Fill::Derived),
            ("is_self_referencing", TEXT, Fill::Text("NO")),
            ("identity_start", TEXT, Fill::Derived),
            ("identity_increment", TEXT, Fill::Derived),
            ("identity_maximum", TEXT, Fill::Derived),
            ("identity_minimum", TEXT, Fill::Derived),
            ("identity_cycle", TEXT, Fill::Derived),
            ("generation_expression", TEXT, Fill::Null),
            ("is_updatable", TEXT, Fill::Derived),
        ],
    ),
    (
        "information_schema.key_column_usage",
        &[
            ("constraint_catalog", TEXT, Fill::Database),
            ("constraint_schema", TEXT, Fill::Same("table_schema")),
            ("table_catalog", TEXT, Fill::Database),
        ],
    ),
    (
        "information_schema.referential_constraints",
        &[
            ("constraint_catalog", TEXT, Fill::Database),
            ("unique_constraint_catalog", TEXT, Fill::Database),
        ],
    ),
    (
        "information_schema.schemata",
        &[
            ("schema_owner", TEXT, Fill::Text("root")),
            ("default_character_set_catalog", TEXT, Fill::Null),
            ("default_character_set_schema", TEXT, Fill::Null),
            ("default_character_set_name", TEXT, Fill::Null),
            ("sql_path", TEXT, Fill::Null),
        ],
    ),
    (
        "information_schema.table_constraints",
        &[
            ("constraint_catalog", TEXT, Fill::Database),
            ("constraint_schema", TEXT, Fill::Same("table_schema")),
            ("table_catalog", TEXT, Fill::Database),
            ("is_deferrable", TEXT, Fill::Text("NO")),
            ("initially_deferred", TEXT, Fill::Text("NO")),
            ("enforced", TEXT, Fill::Text("YES")),
            ("nulls_distinct", TEXT, Fill::Derived),
        ],
    ),
    (
        "information_schema.tables",
        &[
            ("table_catalog", TEXT, Fill::Database),
            ("self_referencing_column_name", TEXT, Fill::Null),
            ("reference_generation", TEXT, Fill::Null),
            ("user_defined_type_catalog", TEXT, Fill::Null),
            ("user_defined_type_schema", TEXT, Fill::Null),
            ("user_defined_type_name", TEXT, Fill::Null),
            ("is_insertable_into", TEXT, Fill::Derived),
            ("is_typed", TEXT, Fill::Text("NO")),
            ("commit_action", TEXT, Fill::Null),
        ],
    ),
    (
        "information_schema.views",
        &[
            ("table_catalog", TEXT, Fill::Database),
            ("check_option", TEXT, Fill::Text("NONE")),
            ("is_updatable", TEXT, Fill::Derived),
            ("is_insertable_into", TEXT, Fill::Derived),
            ("is_trigger_updatable", TEXT, Fill::Text("NO")),
            ("is_trigger_deletable", TEXT, Fill::Text("NO")),
            ("is_trigger_insertable_into", TEXT, Fill::Text("NO")),
        ],
    ),
    ("pg_catalog.pg_am", &[("amhandler", REGPROC, Fill::Derived)]),
    ("pg_catalog.pg_attrdef", &[("oid", OID, Fill::Derived)]),
    (
        "pg_catalog.pg_attribute",
        &[
            ("attlen", SMALLINT, Fill::Derived),
            ("attndims", SMALLINT, Fill::Derived),
            ("attbyval", BOOL, Fill::Derived),
            ("attalign", CHAR, Fill::Derived),
            ("atthasmissing", BOOL, Fill::Bool(false)),
            ("attislocal", BOOL, Fill::Bool(true)),
            ("attinhcount", SMALLINT, Fill::Int(0)),
            ("attoptions", TEXTS, Fill::Null),
            ("attfdwoptions", TEXTS, Fill::Null),
            ("attmissingval", TEXT, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_class",
        &[
            ("tableoid", OID, Fill::Int(1259)),
            ("relfilenode", OID, Fill::Int(0)),
            ("relpages", INT, Fill::Int(0)),
            ("relallvisible", INT, Fill::Int(0)),
            ("relallfrozen", INT, Fill::Int(0)),
            ("relisshared", BOOL, Fill::Bool(false)),
            ("relnatts", SMALLINT, Fill::Derived),
            ("relhassubclass", BOOL, Fill::Bool(false)),
            ("relispopulated", BOOL, Fill::Bool(true)),
            ("relrewrite", OID, Fill::Int(0)),
            ("relfrozenxid", TEXT, Fill::Null),
            ("relminmxid", TEXT, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_collation",
        &[
            ("collnamespace", OID, Fill::Int(11)),
            ("collowner", OID, Fill::Int(OWNER)),
            ("collencoding", INT, Fill::Int(-1)),
            ("collcollate", TEXT, Fill::Derived),
            ("collctype", TEXT, Fill::Derived),
            ("colllocale", TEXT, Fill::Null),
            ("collicurules", TEXT, Fill::Null),
            ("collversion", TEXT, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_constraint",
        &[
            ("confupdtype", CHAR, Fill::Derived),
            ("confdeltype", CHAR, Fill::Derived),
            ("confmatchtype", CHAR, Fill::Derived),
            ("conpfeqop", OIDS, Fill::Null),
            ("conppeqop", OIDS, Fill::Null),
            ("conffeqop", OIDS, Fill::Null),
            ("confdelsetcols", SMALLINTS, Fill::Null),
            ("conexclop", OIDS, Fill::Null),
            ("conbin", TEXT, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_database",
        &[
            ("datistemplate", BOOL, Fill::Bool(false)),
            ("datallowconn", BOOL, Fill::Bool(true)),
            ("dathasloginevt", BOOL, Fill::Bool(false)),
            ("datconnlimit", INT, Fill::Int(-1)),
            ("datfrozenxid", TEXT, Fill::Null),
            ("datminmxid", TEXT, Fill::Null),
            ("datlocale", TEXT, Fill::Null),
            ("datcollversion", TEXT, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_extension",
        &[
            ("tableoid", OID, Fill::Int(3079)),
            ("extconfig", OIDS, Fill::Null),
            ("extcondition", TEXTS, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_index",
        &[
            ("indisexclusion", BOOL, Fill::Bool(false)),
            ("indimmediate", BOOL, Fill::Bool(true)),
            ("indcheckxmin", BOOL, Fill::Bool(false)),
            ("indislive", BOOL, Fill::Bool(true)),
            ("indcollation", OID_VECTOR, Fill::Derived),
            ("indclass", OID_VECTOR, Fill::Derived),
        ],
    ),
    ("pg_catalog.pg_indexes", &[("tablespace", NAME, Fill::Null)]),
    (
        "pg_catalog.pg_language",
        &[
            ("lanowner", OID, Fill::Int(OWNER)),
            ("lanispl", BOOL, Fill::Bool(false)),
            ("lanpltrusted", BOOL, Fill::Derived),
            ("lanplcallfoid", OID, Fill::Int(0)),
            ("laninline", OID, Fill::Int(0)),
            ("lanvalidator", OID, Fill::Int(0)),
            ("lanacl", TEXTS, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_proc",
        &[
            ("procost", REAL, Fill::Null),
            ("prorows", REAL, Fill::Null),
            ("provariadic", OID, Fill::Null),
            ("prosupport", REGPROC, Fill::Null),
            ("proisstrict", BOOL, Fill::Null),
            ("proretset", BOOL, Fill::Derived),
            ("pronargs", SMALLINT, Fill::Derived),
            ("pronargdefaults", SMALLINT, Fill::Derived),
            ("proargtypes", OID_VECTOR, Fill::Derived),
            ("proallargtypes", OIDS, Fill::Null),
            ("proargmodes", TEXTS, Fill::Null),
            ("proargnames", TEXTS, Fill::Derived),
            ("proargdefaults", TEXT, Fill::Null),
            ("protrftypes", OIDS, Fill::Null),
            ("probin", TEXT, Fill::Null),
            ("prosqlbody", TEXT, Fill::Null),
            ("proconfig", TEXTS, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_roles",
        &[
            ("rolpassword", TEXT, Fill::Text("********")),
            ("rolconfig", TEXTS, Fill::Null),
        ],
    ),
    (
        "pg_catalog.pg_type",
        &[
            ("typispreferred", BOOL, Fill::Derived),
            ("typisdefined", BOOL, Fill::Bool(true)),
            ("typsubscript", REGPROC, Fill::Derived),
            ("typinput", REGPROC, Fill::Derived),
            ("typoutput", REGPROC, Fill::Derived),
            ("typreceive", REGPROC, Fill::Derived),
            ("typsend", REGPROC, Fill::Derived),
            ("typmodin", REGPROC, Fill::Derived),
            ("typmodout", REGPROC, Fill::Derived),
            ("typanalyze", REGPROC, Fill::Derived),
            ("typstorage", CHAR, Fill::Derived),
            ("typndims", INT, Fill::Int(0)),
            ("typdefaultbin", TEXT, Fill::Null),
        ],
    ),
];

fn columns(relation: &str) -> &'static [Column] {
    RELATIONS
        .iter()
        .find(|(name, _)| *name == relation)
        .map_or(&[], |(_, columns)| columns)
}

fn data_type(oid: u32) -> DataType {
    let array = |element| DataType::Array(Box::new(element));
    match oid {
        BOOL => DataType::Boolean,
        CHAR => DataType::Char { length: Some(1) },
        NAME => DataType::Name,
        SMALLINT => DataType::SmallInt,
        INT => DataType::Int,
        REGPROC => DataType::ObjectId(ObjectIdKind::RegProc),
        OID => DataType::ObjectId(ObjectIdKind::Oid),
        REAL => DataType::Extended(cassie_core::types::ExtendedType::Real),
        SMALLINTS => array(DataType::SmallInt),
        TEXTS => array(DataType::Text),
        OIDS => array(DataType::ObjectId(ObjectIdKind::Oid)),
        _ => DataType::Text,
    }
}

/// Adds the columns of `relation` that its own schema does not have.
#[must_use]
pub fn complete_schema(
    relation: &str,
    mut schema: Vec<(String, DataType)>,
) -> Vec<(String, DataType)> {
    for (name, oid, _) in columns(relation) {
        if !schema.iter().any(|(existing, _)| existing == name) {
            schema.push(((*name).to_owned(), data_type(*oid)));
        }
    }
    schema
}

/// Adds the values of those columns. A derived one that a row lacks stays without
/// a value, which reads as NULL.
#[must_use]
pub fn complete_rows(
    relation: &str,
    mut rows: Vec<VirtualRow>,
    database: Option<&str>,
) -> Vec<VirtualRow> {
    let columns = columns(relation);
    for row in &mut rows {
        for (name, _, fill) in columns {
            let value = match fill {
                Fill::Null => Value::Null,
                Fill::Bool(value) => Value::Bool(*value),
                Fill::Int(value) => Value::Int64(*value),
                Fill::Text(value) => Value::String((*value).to_owned()),
                Fill::Database => Value::String(database.unwrap_or("postgres").to_owned()),
                Fill::Same(other) => row
                    .iter()
                    .find(|(column, _)| column == other)
                    .map_or(Value::Null, |(_, value)| value.clone()),
                Fill::Derived => {
                    if row.iter().any(|(column, _)| column == name) {
                        continue;
                    }
                    Value::Null
                }
            };
            row.push(((*name).into(), value));
        }
    }
    rows
}
