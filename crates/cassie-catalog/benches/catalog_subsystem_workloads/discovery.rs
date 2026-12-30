use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_catalog::catalog::graph::{ElementKind, KeyPart};
use cassie_catalog::catalog::graph_resolution::ResolvedMapping;
use cassie_catalog::catalog::{
    Catalog, FieldConstraint, GraphKeyColumn, GraphLabelMeta, GraphVertexMeta, PropertyGraphMeta,
};
use cassie_catalog::virtual_views::pg::attributes::{attribute_row, AttributeSpec};
use cassie_catalog::virtual_views::{relations, VirtualRow};
use cassie_core::types::{DataType, Value};

use super::{
    case, count, measure_observed, scalar_index, seed_catalog, table_name, Observation, DATABASE,
};

pub(super) fn measure(runner: &mut CassieStressRunner) {
    tables(runner);
    attributes(runner);
    graph_dependencies(runner);
}

fn tables(runner: &mut CassieStressRunner) {
    for (scale, tables, databases) in [
        ("32-tables-2-databases", 32, 2),
        ("512-tables-16-databases", 512, 16),
    ] {
        let case = case(
            "catalog_discovery_tables",
            scale,
            tables,
            OperationUnit::Batch,
        )
        .parameter("databases", databases.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let catalog = seed_catalog(tables, 4, databases);
        for index in (0..tables).step_by(3) {
            let oid = 0x4000_0000 + u32::try_from(index).expect("bounded index OID");
            catalog.register_index(scalar_index(
                &table_name(index, databases),
                "owner_index",
                "field_000",
                oid,
            ));
        }
        should_emit_only_sorted_tables_in_current_database(&catalog, tables, databases);
        measure_observed(runner, case, started, 8, || {
            let rows = relations::rows(black_box(&catalog), "pg_catalog.pg_tables", Some(DATABASE))
                .expect("pg_tables");
            Observation::counts(1, black_box(rows).len())
        });
    }
}

fn should_emit_only_sorted_tables_in_current_database(
    catalog: &Catalog,
    tables: usize,
    databases: usize,
) {
    // Arrange
    let mut expected = (0..tables)
        .step_by(databases)
        .map(|index| {
            (
                format!("schema_{:02}", index / databases % 8),
                format!("item_{index:04}"),
                index % 3 == 0,
            )
        })
        .collect::<Vec<_>>();
    expected.sort_unstable();
    // Act
    let actual =
        relations::rows(catalog, "pg_catalog.pg_tables", Some(DATABASE)).expect("pg_tables");
    // Assert
    assert_eq!(actual.len(), expected.len());
    for (row, (schema, table, indexed)) in actual.iter().zip(expected) {
        assert_eq!(row.len(), 8);
        assert_eq!(row[0], ("schemaname".into(), Value::String(schema)));
        assert_eq!(row[1], ("tablename".into(), Value::String(table)));
        assert_eq!(row[4], ("hasindexes".into(), Value::Bool(indexed)));
    }
}

struct Attribute {
    table: String,
    name: String,
    relation_oid: i64,
    data_type: DataType,
    attnum: i64,
    dropped: bool,
    constraint: Option<FieldConstraint>,
}

impl Attribute {
    fn materialize(&self, catalog: &Catalog) -> VirtualRow {
        attribute_row(
            catalog,
            &self.table,
            &AttributeSpec {
                field_name: &self.name,
                data_type: &self.data_type,
                attnum: self.attnum,
                constraint: self.constraint.as_ref(),
                is_dropped: self.dropped,
            },
            Some(DATABASE),
        )
    }
}

fn attributes(runner: &mut CassieStressRunner) {
    const FIELDS: usize = 16;
    const TABLES: usize = 32;
    const DATABASES: usize = 2;
    let case = case(
        "catalog_discovery_attributes",
        "256-owner-attributes",
        FIELDS * TABLES / DATABASES,
        OperationUnit::ResultRow,
    )
    .parameter("databases", DATABASES.to_string())
    .parameter("fields", FIELDS.to_string());
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let catalog = seed_catalog(TABLES, FIELDS, DATABASES);
    let owner_tables = (0..TABLES).step_by(DATABASES);
    let input = owner_tables
        .flat_map(|table| {
            (0..FIELDS).map(move |field| {
                let attnum = i64::try_from(field + 1).expect("bounded attribute number");
                let relation_oid = 16_385 + i64::try_from(table).expect("bounded table number");
                let dropped = field == 6;
                let name = if dropped {
                    "........pg.dropped.7........".to_owned()
                } else {
                    format!("field_{field:03}")
                };
                let data_type = if field % 2 == 0 {
                    DataType::BigInt
                } else {
                    DataType::Text
                };
                let constraint = (field == 0).then(|| {
                    let mut metadata = FieldConstraint::new(&name);
                    metadata.not_null = true;
                    metadata
                });
                Attribute {
                    table: table_name(table, DATABASES),
                    name,
                    relation_oid,
                    data_type,
                    attnum,
                    dropped,
                    constraint,
                }
            })
        })
        .collect::<Vec<_>>();
    should_preserve_attribute_identities_and_dropped_slots(&catalog, &input);
    measure_observed(runner, case, started, 8, || {
        let rows = input
            .iter()
            .map(|column| column.materialize(black_box(&catalog)))
            .collect::<Vec<_>>();
        let produced = black_box(rows).len();
        Observation::counts(produced, produced)
    });
}

fn should_preserve_attribute_identities_and_dropped_slots(catalog: &Catalog, input: &[Attribute]) {
    // Arrange
    let attributes = input.iter();
    // Act
    let rows = attributes
        .clone()
        .map(|attribute| attribute.materialize(catalog));
    // Assert
    for (expected, row) in attributes.zip(rows) {
        let type_oid = if expected.dropped {
            0
        } else if expected.attnum % 2 == 1 {
            20
        } else {
            25
        };
        assert_eq!(row.len(), 16);
        assert_eq!(
            row[0],
            ("attrelid".into(), Value::Int64(expected.relation_oid))
        );
        assert_eq!(
            row[2],
            ("attname".into(), Value::String(expected.name.clone()))
        );
        assert_eq!(row[3], ("attnum".into(), Value::Int64(expected.attnum)));
        assert_eq!(row[4], ("atttypid".into(), Value::Int64(type_oid)));
        assert_eq!(
            row[5],
            ("attnotnull".into(), Value::Bool(expected.attnum == 1))
        );
        assert_eq!(
            row[8],
            ("attisdropped".into(), Value::Bool(expected.dropped))
        );
        assert_eq!(row[9], ("attidentity".into(), Value::String(String::new())));
        assert_eq!(
            row[10],
            ("attgenerated".into(), Value::String(String::new()))
        );
    }
}

fn graph_dependencies(runner: &mut CassieStressRunner) {
    const GRAPHS: usize = 32;
    let case = case(
        "catalog_graph_dependency_batch",
        "32-graphs",
        GRAPHS,
        OperationUnit::Batch,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let catalog = seed_catalog(GRAPHS * 2, 4, 2);
    let table = table_name(0, 2);
    let mut selected = None;
    for index in 0..GRAPHS {
        let graph = PropertyGraphMeta {
            name: format!("{DATABASE}.schema_00.graph_{index:02}"),
            object_id: count(index) + 100,
            graph_id: format!("00000000-0000-0000-0000-{index:012x}"),
            database_id: "00000000-0000-0000-0001-000000000000".to_owned(),
            vertices: vec![GraphVertexMeta {
                mapping_id: format!("00000000-0000-0000-0002-{index:012x}"),
                alias: "vertex".to_owned(),
                table: table_name(index * 2, 2),
                key: vec![GraphKeyColumn {
                    name: "field_000".to_owned(),
                    data_type: DataType::BigInt,
                }],
                labels: vec![GraphLabelMeta {
                    name: "vertex".to_owned(),
                    properties: Vec::new(),
                }],
            }],
            edges: Vec::new(),
        };
        if index == 0 {
            selected = Some(
                ResolvedMapping::by_alias(&graph, "vertex", ElementKind::Vertex)
                    .expect("defined vertex"),
            );
        }
        catalog.register_property_graph(graph);
    }
    let mapping = selected.expect("first graph");
    let reference = mapping.element(vec![KeyPart::BigInt(42)]);
    // Arrange
    let expected = "db_00.schema_00.graph_00";
    // Act
    let dependents = catalog.property_graphs_mapping_table(&table);
    let actual = catalog
        .resolve_element_ref(&reference, DATABASE)
        .expect("live graph reference");
    // Assert
    assert!(dependents
        .iter()
        .map(|graph| graph.name.as_str())
        .eq([expected]));
    assert_eq!(actual.graph_name, expected);
    assert_eq!(actual.table, table);
    assert_eq!(
        actual.mapping_id.to_string(),
        "00000000-0000-0000-0002-000000000000"
    );
    assert_eq!(actual.key[0].name, "field_000");
    assert!(catalog.resolve_element_ref(&reference, "db_01").is_err());
    measure_observed(runner, case, started, 16, || {
        let dependents = catalog.property_graphs_mapping_table(black_box(&table));
        let resolved = catalog
            .resolve_element_ref(black_box(&reference), DATABASE)
            .expect("reference");
        black_box(resolved);
        Observation::counts(1, black_box(dependents).len())
    });
}
