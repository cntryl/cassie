use cassie_binder::ast::{ParsedStatement, QueryStatement};
use cassie_binder::catalog_scope::parse_statement_in_catalog;
use cassie_binder::parser::{parse_statement, SqlError};
use cassie_binder::BindingContext;
use cassie_catalog::catalog::Catalog;
use cassie_core::catalog::composite_type::{CompositeTypeMeta, COMPOSITE_TYPE_FORMAT_VERSION};
use cassie_core::catalog::domain_type::{DomainTypeMeta, DOMAIN_TYPE_FORMAT_VERSION};
use cassie_core::catalog::enum_type::{EnumTypeMeta, ENUM_TYPE_FORMAT_VERSION};
use cassie_core::types::{composite::CompositeField, enum_type::EnumMember, DataType};

type DeclaredTypes = [(&'static str, &'static str, &'static str); 2];

pub const TYPE_DECLARATIONS: usize = 5;
pub const CONTEXT_COUNT: usize = 4;
const SQL: &str = "CREATE TABLE staged (kind dual, amount quantity)";

pub struct CatalogFixture {
    catalog: Catalog,
    cases: [(BindingContext, &'static str, Option<DeclaredTypes>); CONTEXT_COUNT],
}

impl CatalogFixture {
    pub fn new() -> Self {
        let catalog = Catalog::new();
        catalog.register_enum_type(EnumTypeMeta {
            format_version: ENUM_TYPE_FORMAT_VERSION,
            database: "db".to_owned(),
            name: "db.north.dual".to_owned(),
            object_id: 1_000,
            array_object_id: 1_001,
            owner_oid: 10,
            revision: 1,
            members: vec![EnumMember {
                member_id: 1_010,
                label: "low".to_owned(),
                sort_order: 1.0,
                uncommitted: false,
            }],
        });
        catalog.register_composite_type(CompositeTypeMeta {
            format_version: COMPOSITE_TYPE_FORMAT_VERSION,
            database: "db".to_owned(),
            name: "db.south.dual".to_owned(),
            object_id: 2_000,
            array_object_id: 2_001,
            relation_object_id: 2_002,
            owner_oid: 10,
            revision: 1,
            fields: vec![CompositeField {
                name: "value".to_owned(),
                data_type: DataType::Int,
            }],
            dropped_positions: Vec::new(),
        });
        for (name, database, object_id, base) in [
            ("db.south.quantity", "db", 3_000, DataType::Int),
            ("db.north.quantity", "db", 4_000, DataType::BigInt),
            ("other.north.quantity", "other", 5_000, DataType::SmallInt),
        ] {
            catalog.register_domain_type(DomainTypeMeta {
                format_version: DOMAIN_TYPE_FORMAT_VERSION,
                database: database.to_owned(),
                name: name.to_owned(),
                object_id,
                array_object_id: object_id + 1,
                owner_oid: 10,
                revision: 1,
                base,
                not_null: true,
                default: None,
                checks: Vec::new(),
            });
        }
        Self {
            catalog,
            cases: [
                (
                    context("db", &["north", "south"]),
                    SQL,
                    Some([
                        ("kind", "enum", "db.north.dual"),
                        ("amount", "domain", "db.north.quantity"),
                    ]),
                ),
                (
                    context("db", &["south", "north"]),
                    SQL,
                    Some([
                        ("kind", "composite", "db.south.dual"),
                        ("amount", "domain", "db.south.quantity"),
                    ]),
                ),
                (
                    context("other", &["north", "south"]),
                    "CREATE TABLE staged (amount quantity, backup north.quantity)",
                    Some([
                        ("amount", "domain", "other.north.quantity"),
                        ("backup", "domain", "other.north.quantity"),
                    ]),
                ),
                (context("other", &["north", "south"]), SQL, None),
            ],
        }
    }

    pub fn parse(&self, index: usize) -> Result<ParsedStatement, SqlError> {
        let (context, sql, _) = &self.cases[index];
        parse_statement_in_catalog(&self.catalog, context, sql)
    }

    pub fn should_resolve_types_against_the_current_database_and_search_order(&self) {
        // Arrange
        let expected: Vec<_> = self
            .cases
            .iter()
            .map(|(_, _, expected)| *expected)
            .collect();
        // Act
        let actual = (0..CONTEXT_COUNT).map(|index| self.parse(index));
        // Assert
        for (expected, actual) in expected.into_iter().zip(actual) {
            if let Some(expected) = expected {
                let statement = actual.expect("registered types resolve");
                let QueryStatement::CreateTable(table) = statement.statement else {
                    panic!("expected CREATE TABLE syntax");
                };
                let observed = table.fields.iter().map(|field| {
                    let (category, name) = match &field.data_type {
                        DataType::Enum(kind) => ("enum", kind.qualified_name.as_str()),
                        DataType::Composite(kind) => ("composite", kind.qualified_name.as_str()),
                        DataType::Domain(kind) => ("domain", kind.qualified_name.as_str()),
                        kind => panic!("unexpected type {kind:?}"),
                    };
                    (field.name.as_str(), category, name)
                });
                assert!(observed.eq(expected));
            } else {
                assert!(actual
                    .expect_err("type from another database")
                    .to_string()
                    .contains("dual"));
            }
        }
        assert!(
            parse_statement(self.cases[0].1).is_err(),
            "type scopes retire after parsing"
        );
    }
}

fn context(database: &str, schemas: &[&str]) -> BindingContext {
    BindingContext::scoped(
        database,
        schemas.iter().map(|&name| name.to_owned()).collect(),
    )
}
