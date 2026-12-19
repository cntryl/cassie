use std::collections::HashMap;

use cassie_bench_support::stress::CassieStressRunner;
use cassie_core::catalog::domain_type::DomainTypeMeta;
use cassie_core::types::{DataType, DomainCheck, DomainType};
use cassie_ddl::lifecycle::{
    domain_constraints, enum_labels,
    index_key_order::{index_key_order_is_sort_order, key_order_matches_value_order},
    schema_object_names::{object_in_schema, rewrite_relation_name_from_map},
};
use cassie_runtime::CassieError;

use super::{kernel, measure, text_evidence};

pub(super) fn run(runner: &mut CassieStressRunner) {
    schemas(runner);
    index_order(runner);
    enum_label(runner);
    domain_check(runner);
}

fn schemas(runner: &mut CassieStressRunner) {
    for (workload, member) in [
        ("ddl_schema_object_member", true),
        ("ddl_schema_object_wrong_database", false),
    ] {
        measure(
            runner,
            kernel(workload),
            96,
            || {
                std::array::from_fn(|i| {
                    let owner = if member {
                        format!("db_{i}")
                    } else {
                        format!("other_{i}")
                    };
                    (format!(r#"{owner}.app."Item.{i}""#), format!("db_{i}.app"))
                })
            },
            |(name, schema)| object_in_schema(name, schema),
            |_, actual| assert_eq!(actual, member),
            u64::from,
        );
    }
    for workload in [
        "ddl_schema_name_explicit",
        "ddl_schema_name_fallback",
        "ddl_schema_name_unchanged",
    ] {
        measure(
            runner,
            kernel(workload),
            64,
            || std::array::from_fn(|i| SchemaMove::new(i, workload)),
            |input| {
                rewrite_relation_name_from_map(
                    &input.name,
                    &input.renames,
                    &input.current,
                    &input.next,
                )
            },
            |input, actual| assert_eq!(actual, input.expected),
            |actual| text_evidence(&actual),
        );
    }
}

struct SchemaMove {
    name: String,
    current: String,
    next: String,
    renames: HashMap<String, String>,
    expected: String,
}

impl SchemaMove {
    fn new(i: usize, workload: &str) -> Self {
        let local = format!(r#""Item.{i}""#);
        let current = format!("db_{i}.app");
        let next = format!(r#"db_{i}."Archived Area""#);
        let mut renames = HashMap::new();
        let (name, expected) = match workload {
            "ddl_schema_name_explicit" => {
                let name = format!("db_{i}.other.{local}");
                let expected = format!("{next}.mapped_{i}");
                renames.insert(name.clone(), expected.clone());
                (name, expected)
            }
            "ddl_schema_name_fallback" => (format!("{current}.{local}"), format!("{next}.{local}")),
            _ => {
                let name = format!("other_{i}.app.{local}");
                (name.clone(), name)
            }
        };
        Self {
            name,
            current,
            next,
            renames,
            expected,
        }
    }
}

fn index_order(runner: &mut CassieStressRunner) {
    measure(
        runner,
        kernel("ddl_index_key_equality"),
        160,
        || {
            [
                (DataType::Int, true),
                (DataType::Float, false),
                (DataType::Name, true),
                (DataType::Text, false),
                (DataType::Jsonb, true),
                (DataType::JsonPath, false),
                (domain(DataType::BigInt), true),
                (domain(DataType::Date), false),
            ]
        },
        |(ty, _)| key_order_matches_value_order(ty),
        |(_, expected), actual| assert_eq!(actual, *expected),
        u64::from,
    );
    measure(
        runner,
        kernel("ddl_index_key_sort"),
        160,
        || {
            [
                (Some(DataType::Int), true),
                (Some(DataType::Float), true),
                (Some(DataType::Name), false),
                (Some(DataType::Text), false),
                (Some(DataType::Jsonb), false),
                (Some(DataType::Uuid), true),
                (Some(domain(DataType::BigInt)), false),
                (None, false),
            ]
        },
        |(ty, _)| index_key_order_is_sort_order(ty.as_ref()),
        |(_, expected), actual| assert_eq!(actual, *expected),
        u64::from,
    );
}

fn domain(base: DataType) -> DataType {
    DataType::Domain(
        DomainType {
            oid: 18_001,
            array_oid: 18_002,
            qualified_name: "bench.app.small_count".to_owned(),
            name: "small_count".to_owned(),
            revision: 1,
            base,
            not_null: false,
            default: None,
            checks: Vec::new(),
        }
        .into(),
    )
}

fn enum_label(runner: &mut CassieStressRunner) {
    for (workload, bytes, permitted) in [
        ("ddl_enum_label_byte_boundary", 63, true),
        ("ddl_enum_label_too_long", 64, false),
    ] {
        measure(
            runner,
            kernel(workload).parameter("label_bytes", bytes.to_string()),
            128,
            || {
                std::array::from_fn(|i| {
                    let suffix = format!("é{i}");
                    format!("{}{suffix}", "x".repeat(bytes - suffix.len()))
                })
            },
            |label| enum_labels::validate_label(label),
            |label, outcome| {
                assert_eq!(label.len(), bytes);
                if permitted {
                    outcome.expect("63-byte enum label is accepted");
                } else {
                    let Err(CassieError::Diagnostic(error)) = outcome else {
                        panic!("expected an enum label diagnostic");
                    };
                    assert_eq!(error.sql_state, "42602");
                    assert_eq!(error.message, format!(r#"invalid enum label "{label}""#));
                    assert_eq!(
                        error.detail.as_deref(),
                        Some("Labels must be 63 bytes or less.")
                    );
                }
            },
            diagnostic_evidence,
        );
    }
}

struct RenameCheck {
    domain: DomainTypeMeta,
    from: String,
    to: String,
    expected: Option<(&'static str, String)>,
}

impl RenameCheck {
    fn new(i: usize) -> Self {
        let old = format!("positive_{i}");
        let other = format!("bounded_{i}");
        let domain = DomainTypeMeta {
            format_version: 1,
            database: "bench".to_owned(),
            name: format!("bench.app.metric_{i}"),
            object_id: 100,
            array_object_id: 101,
            owner_oid: 10,
            revision: 1,
            base: DataType::Int,
            not_null: false,
            default: None,
            checks: vec![
                DomainCheck {
                    name: old.clone(),
                    sql: "VALUE > 0".to_owned(),
                    validated: true,
                },
                DomainCheck {
                    name: other.clone(),
                    sql: "VALUE < 100".to_owned(),
                    validated: false,
                },
            ],
        };
        let new = format!("metric_check_{i}");
        let (from, to, expected) = match i % 4 {
            2 => (
                old,
                other.clone(),
                Some((
                    "42710",
                    format!(r#"constraint "{other}" for domain "metric_{i}" already exists"#),
                )),
            ),
            3 => {
                let missing = format!("missing_{i}");
                let message =
                    format!(r#"constraint "{missing}" of domain "metric_{i}" does not exist"#);
                (missing, new, Some(("42704", message)))
            }
            _ => (old, new, None),
        };
        Self {
            domain,
            from,
            to,
            expected,
        }
    }
}

fn domain_check(runner: &mut CassieStressRunner) {
    measure(
        runner,
        kernel("ddl_domain_constraint_rename").parameter("input_ownership", "cloned"),
        64,
        || std::array::from_fn(RenameCheck::new),
        |input| {
            let mut domain = input.domain.clone();
            let outcome =
                domain_constraints::rename_constraint(&mut domain, &input.from, &input.to);
            (outcome, domain)
        },
        |input, (outcome, domain)| {
            let mut expected = input.domain.clone();
            if let Some((state, message)) = &input.expected {
                let Err(CassieError::Diagnostic(diagnostic)) = outcome else {
                    panic!("expected a domain constraint diagnostic");
                };
                assert_eq!(diagnostic.sql_state, *state);
                assert_eq!(&diagnostic.message, message);
            } else {
                outcome.expect("unambiguous rename");
                expected.checks[0].name.clone_from(&input.to);
            }
            assert_eq!(domain, expected);
        },
        |(outcome, domain)| diagnostic_evidence(outcome) + text_evidence(&domain.checks[0].name),
    );
}

fn diagnostic_evidence(outcome: Result<(), CassieError>) -> u64 {
    match outcome {
        Ok(()) => 1,
        Err(CassieError::Diagnostic(error)) => text_evidence(&error.message),
        Err(error) => panic!("unexpected diagnostic: {error}"),
    }
}
