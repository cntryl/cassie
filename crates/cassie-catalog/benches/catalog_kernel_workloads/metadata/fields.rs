use cassie_bench_support::stress::CassieStressRunner;
use cassie_catalog::catalog::Catalog;
use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_core::types::{DataType, DomainRef, DomainType};

use super::super::{lookup, measure, measure_checked, operation, text_evidence, VARIANTS};

const SCHEMA_FIELDS: usize = 32;
const TYPES: [DataType; VARIANTS] = [
    DataType::Boolean,
    DataType::SmallInt,
    DataType::Int,
    DataType::BigInt,
    DataType::Float,
    DataType::Text,
    DataType::Uuid,
    DataType::Date,
];

pub(super) fn run(runner: &mut CassieStressRunner) {
    schema_fields(runner);
    catalog_field_types(runner);
    declarations(runner);
}

fn fixture_fields(index: usize) -> Vec<(String, DataType)> {
    let mut fields = Vec::with_capacity(SCHEMA_FIELDS);
    fields.push((format!("start_{index}"), TYPES[index].clone()));
    for i in 1..SCHEMA_FIELDS - 1 {
        fields.push((format!("between_{i}"), DataType::Text));
    }
    fields.push((format!("Mixed.Key_{index}"), TYPES[index].clone()));
    fields
}

fn schema_fields(runner: &mut CassieStressRunner) {
    for workload in [
        "catalog_schema_field_first",
        "catalog_schema_field_tail",
        "catalog_schema_field_miss",
    ] {
        measure_checked(
            runner,
            lookup(workload).parameter("schema_fields", SCHEMA_FIELDS.to_string()),
            96,
            || {
                (
                    (),
                    std::array::from_fn(|i| {
                        let collection = format!("bench.app.record_{i}");
                        let fields = fixture_fields(i)
                            .into_iter()
                            .map(|(name, ty)| FieldMeta::declared(name, ty, false, None))
                            .collect();
                        let request = match workload {
                            "catalog_schema_field_first" => format!("start_{i}"),
                            "catalog_schema_field_tail" => format!("Mixed.Key_{i}"),
                            _ => format!("mixed.Key_{i}"),
                        };
                        let expected = if workload == "catalog_schema_field_miss" {
                            None
                        } else {
                            Some(TYPES[i].clone())
                        };
                        (CollectionSchema { collection, fields }, request, expected)
                    }),
                )
            },
            |(), (schema, name, expected)| {
                let result = schema.field(name);
                assert_eq!(result.map(|field| &field.data_type), expected.as_ref());
                assert_eq!(
                    result.map(|field| field.name.as_str()),
                    expected.as_ref().map(|_| name.as_str())
                );
            },
            |(), (schema, name, _)| {
                schema.field(name).map_or(1, |field| {
                    text_evidence(&field.name) + type_evidence(&field.data_type)
                })
            },
        );
    }
}

fn catalog_field_types(runner: &mut CassieStressRunner) {
    for workload in ["catalog_field_type_quoted_tail", "catalog_field_type_miss"] {
        measure(
            runner,
            lookup(workload).parameter("schema_fields", SCHEMA_FIELDS.to_string()),
            24,
            || {
                let catalog = Catalog::new();
                let inputs = std::array::from_fn(|i| {
                    let collection = format!("bench.app.record_{i}");
                    catalog.register_collection(&collection, fixture_fields(i));
                    let (request, expected) = if workload == "catalog_field_type_quoted_tail" {
                        (format!(r#""Mixed.Key_{i}""#), Some(TYPES[i].clone()))
                    } else {
                        (format!(r#""mixed.Key_{i}""#), None)
                    };
                    (collection, request, expected)
                });
                (catalog, inputs)
            },
            |catalog, (collection, request, _)| catalog.field_type(collection, request),
            |_, (_, _, expected), actual| assert_eq!(&actual, expected),
            |actual| actual.as_ref().map_or(1, type_evidence),
        );
    }
}

fn declarations(runner: &mut CassieStressRunner) {
    measure(
        runner,
        operation("catalog_schema_declared_id"),
        96,
        || {
            (
                (),
                std::array::from_fn(|i| {
                    let mut schema = CollectionSchema::new(format!("bench.app.identity_{i}"));
                    let hit = !i.is_multiple_of(2);
                    let name = if hit {
                        "ID".to_owned()
                    } else {
                        format!("identifier_{i}")
                    };
                    schema.fields = fixture_fields(i)
                        .into_iter()
                        .map(|(name, data_type)| FieldMeta::declared(name, data_type, false, None))
                        .collect();
                    schema.fields[i].name = name;
                    (schema, hit)
                }),
            )
        },
        |(), (schema, _)| schema.declares_id(),
        |(), (_, expected), actual| assert_eq!(actual, *expected),
        u64::from,
    );
    measure(
        runner,
        operation("catalog_field_declared_domain").parameter("input_ownership", "cloned"),
        64,
        || {
            (
                (),
                std::array::from_fn(|i| {
                    let oid = 18_000 + u32::try_from(i).expect("variant index fits u32");
                    let base = TYPES[i].clone();
                    let field = format!("domain_field_{i}");
                    let indexed = i.is_multiple_of(2);
                    let domain = DomainRef::new(DomainType {
                        oid,
                        array_oid: oid + 100,
                        qualified_name: format!("bench.app.domain_{i}"),
                        name: format!("domain_{i}"),
                        revision: 1,
                        base: base.clone(),
                        not_null: false,
                        default: None,
                        checks: Vec::new(),
                    });
                    (field, DataType::Domain(domain), base, oid, indexed)
                }),
            )
        },
        |(), (name, ty, _, _, indexed)| {
            FieldMeta::declared(name.clone(), ty.clone(), *indexed, Some(1.0))
        },
        |(), (name, _, base, oid, indexed), actual| {
            assert_eq!(&actual.name, name);
            assert_eq!(&actual.data_type, base);
            assert_eq!(actual.domain.map(|domain| domain.oid), Some(*oid));
            assert_eq!(actual.is_indexed, *indexed);
            assert_eq!(actual.boost.map(f32::to_bits), Some(1.0_f32.to_bits()));
        },
        |actual| {
            actual
                .domain
                .as_ref()
                .map_or(1, |domain| u64::from(domain.oid))
                + type_evidence(&actual.data_type)
                + text_evidence(&actual.name)
                + u64::from(actual.is_indexed)
        },
    );
}

fn type_evidence(data_type: &DataType) -> u64 {
    match data_type {
        DataType::Boolean => 2,
        DataType::SmallInt => 3,
        DataType::Int => 4,
        DataType::BigInt => 5,
        DataType::Float => 6,
        DataType::Text => 7,
        DataType::Uuid => 8,
        DataType::Date => 9,
        _ => 0,
    }
}
