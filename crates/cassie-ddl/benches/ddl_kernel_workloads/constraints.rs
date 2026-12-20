use cassie_bench_support::stress::CassieStressRunner;
use cassie_core::catalog::declarations::UniqueNullPolicy;
use cassie_ddl::constraint_lifecycle::{
    assign_composite_primary_key_name, plan_constraint_drop, validate_constraint_index_attachment,
    ConstraintDropPlan,
};
use cassie_sql::catalog_declarations::{IndexKind, IndexMeta};
use cassie_sql::declarations::FieldConstraint;

use super::{kernel, measure, measure_mut, optional_text_evidence, text_evidence};

type Constraint = FieldConstraint<()>;

pub(super) fn run(runner: &mut CassieStressRunner) {
    primary_keys(runner);
    dropping(runner);
    attachment(runner);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyCase {
    Pair,
    Interleaved,
    NamedFirst,
    NamedLast,
    Singleton,
}

struct KeyInput {
    table: String,
    fields: Vec<Constraint>,
    expected_names: Vec<Option<String>>,
    reset: bool,
}

impl KeyInput {
    fn new(variant: usize, shape: KeyCase) -> Self {
        let local_table = format!("orders_{variant}");
        let positions: &[usize] = match shape {
            KeyCase::Pair => &[0, 1],
            KeyCase::Singleton => &[0],
            _ => &[0, 3, 6, 9],
        };
        let count = match shape {
            KeyCase::Pair | KeyCase::Singleton => 2,
            _ => 10,
        };
        let mut fields = (0..count)
            .map(|i| Constraint::new(format!("field_{variant}_{i}")))
            .collect::<Vec<_>>();
        for (ord, &i) in positions.iter().enumerate() {
            fields[i].primary_key = true;
            fields[i].primary_key_ordinal = Some(u32::try_from(ord).expect("ordinal fits u32"));
        }
        let named_position = match shape {
            KeyCase::NamedFirst => Some(0),
            KeyCase::NamedLast => Some(9),
            _ => None,
        };
        if let Some(i) = named_position {
            fields[i].primary_key_name = Some(format!("explicit_{variant}"));
        }
        let reset = matches!(shape, KeyCase::Pair | KeyCase::Interleaved);
        let expected_names = (0..count)
            .map(|i| {
                if reset && positions.contains(&i) {
                    Some(format!("{local_table}_pkey"))
                } else if named_position == Some(i) {
                    Some(format!("explicit_{variant}"))
                } else {
                    None
                }
            })
            .collect();
        Self {
            table: format!("bench.app.{local_table}"),
            fields,
            expected_names,
            reset,
        }
    }
}

fn should_preserve_primary_key_member_metadata(input: &KeyInput) {
    // Arrange
    let mut fields = input.fields.clone();
    // Act
    assign_composite_primary_key_name(&input.table, &mut fields);
    // Assert
    for ((field, original), name) in fields.iter().zip(&input.fields).zip(&input.expected_names) {
        let mut expected = original.clone();
        expected.primary_key_name.clone_from(name);
        assert_eq!(field, &expected);
    }
}

fn primary_keys(runner: &mut CassieStressRunner) {
    for (workload, shape) in [
        ("ddl_primary_key_unnamed_pair", KeyCase::Pair),
        ("ddl_primary_key_unnamed_interleaved", KeyCase::Interleaved),
        ("ddl_primary_key_named_first", KeyCase::NamedFirst),
        ("ddl_primary_key_named_last", KeyCase::NamedLast),
        ("ddl_primary_key_singleton", KeyCase::Singleton),
    ] {
        let reset = if matches!(shape, KeyCase::Pair | KeyCase::Interleaved) {
            "clear_assigned_names"
        } else {
            "unchanged"
        };
        measure_mut(
            runner,
            kernel(workload).parameter("input_reset", reset),
            96,
            || std::array::from_fn(|i| KeyInput::new(i, shape)),
            should_preserve_primary_key_member_metadata,
            |input| {
                assign_composite_primary_key_name(&input.table, &mut input.fields);
                let mut evidence = 0_u64;
                for field in &mut input.fields {
                    evidence += optional_text_evidence(field.primary_key_name.as_deref());
                    if input.reset {
                        field.primary_key_name = None;
                    }
                }
                evidence
            },
        );
    }
}

#[derive(Clone, Copy)]
enum DropCase {
    GeneratedHit,
    SuffixMiss,
    SameSuffixMiss,
    ExplicitHit,
    RequiredMissing,
}

enum ExpectedDrop {
    Found { position: usize, index: String },
    Missing,
    Rejected(String),
}

struct DropInput {
    table: String,
    constraints: Vec<Constraint>,
    name: String,
    if_exists: bool,
    expected: ExpectedDrop,
}

impl DropInput {
    fn new(variant: usize, case: DropCase) -> Self {
        let local_table = format!("products_{variant}");
        let table = format!("bench.app.{local_table}");
        let mut constraints = (0..4)
            .map(|i| {
                let mut field = Constraint::new(format!("code_{variant}_{i}"));
                field.unique = true;
                field.unique_null_policy = UniqueNullPolicy::NotDistinct;
                field
            })
            .collect::<Vec<_>>();
        let position = variant % constraints.len();
        let if_exists = !matches!(case, DropCase::RequiredMissing);
        let (name, expected) = match case {
            DropCase::GeneratedHit => {
                let index = format!("{local_table}_{}_unique", constraints[position].field);
                (
                    index.to_ascii_uppercase(),
                    ExpectedDrop::Found { position, index },
                )
            }
            DropCase::SuffixMiss => (format!("absent_{variant}_other"), ExpectedDrop::Missing),
            DropCase::SameSuffixMiss => (
                format!("{local_table}_absent_{variant}_unique"),
                ExpectedDrop::Missing,
            ),
            DropCase::ExplicitHit => {
                let index = format!("custom_{variant}");
                constraints[position].unique_name = Some(index.clone());
                (
                    index.to_ascii_uppercase(),
                    ExpectedDrop::Found { position, index },
                )
            }
            DropCase::RequiredMissing => {
                let name = format!("absent_{variant}_other");
                let error = format!("constraint '{name}' does not exist on collection '{table}'");
                (name, ExpectedDrop::Rejected(error))
            }
        };
        Self {
            table,
            constraints,
            name,
            if_exists,
            expected,
        }
    }
}

fn check_constraint_drop_plan(
    input: &DropInput,
    result: Result<Option<ConstraintDropPlan<()>>, String>,
) {
    match (&input.expected, result) {
        (ExpectedDrop::Found { position, index }, Ok(Some(plan))) => {
            assert_eq!(plan.dropped_index.as_ref(), Some(index));
            assert_eq!(
                plan.constrained_unique_fields,
                [input.constraints[*position].field.clone()]
            );
            let mut expected = input.constraints.clone();
            expected[*position].unique = false;
            expected[*position].unique_name = None;
            expected[*position].unique_null_policy = UniqueNullPolicy::Distinct;
            assert_eq!(plan.remaining_constraints, expected);
        }
        (ExpectedDrop::Missing, Ok(None)) => {}
        (ExpectedDrop::Rejected(expected), Err(actual)) => assert_eq!(&actual, expected),
        (_, result) => panic!("unexpected constraint plan: {result:?}"),
    }
}

fn dropping(runner: &mut CassieStressRunner) {
    for (workload, shape) in [
        ("ddl_constraint_drop_generated_hit", DropCase::GeneratedHit),
        ("ddl_constraint_drop_suffix_miss", DropCase::SuffixMiss),
        (
            "ddl_constraint_drop_same_suffix_miss",
            DropCase::SameSuffixMiss,
        ),
        ("ddl_constraint_drop_explicit_hit", DropCase::ExplicitHit),
        (
            "ddl_constraint_drop_required_missing",
            DropCase::RequiredMissing,
        ),
    ] {
        measure(
            runner,
            kernel(workload).parameter("input_ownership", "cloned"),
            32,
            || std::array::from_fn(|i| DropInput::new(i, shape)),
            |input| {
                plan_constraint_drop(
                    &input.table,
                    input.constraints.clone(),
                    &input.name,
                    input.if_exists,
                )
            },
            check_constraint_drop_plan,
            |result| match result {
                Ok(Some(plan)) => {
                    optional_text_evidence(plan.dropped_index.as_deref())
                        + plan
                            .constrained_unique_fields
                            .iter()
                            .map(|field| text_evidence(field))
                            .sum::<u64>()
                }
                Ok(None) => 1,
                Err(error) => text_evidence(&error),
            },
        );
    }
}

struct Attachment {
    table: String,
    fields: [Constraint; 2],
    index: IndexMeta,
    expected_error: Option<String>,
}

impl Attachment {
    fn new(i: usize, valid: bool) -> Self {
        let table = format!("bench.app.records_{i}");
        let name = format!("records_{i}_pair_key");
        let fields = [format!("record_{i}"), "revision".to_owned()];
        let declaration = std::array::from_fn(|position| {
            let mut constraint = Constraint::new(fields[position].clone());
            constraint.unique = true;
            if position == 0 {
                constraint.constraint_index_name = Some(name.clone());
            }
            constraint
        });
        let expected_error =
            (!valid).then(|| format!("index '{name}' cannot back a UNIQUE constraint"));
        let index = IndexMeta {
            definition_semantics_version: 0,
            collection: table.clone(),
            name,
            field: fields[0].clone(),
            fields: fields.into(),
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: (!valid).then(|| "revision > 0".to_owned()),
            kind: IndexKind::Scalar,
            unique: true,
            options: std::collections::BTreeMap::new(),
        };
        Self {
            table,
            fields: declaration,
            index,
            expected_error,
        }
    }
}

fn attachment(runner: &mut CassieStressRunner) {
    for (workload, valid) in [
        ("ddl_constraint_attachment_unique", true),
        ("ddl_constraint_attachment_invalid", false),
    ] {
        measure(
            runner,
            kernel(workload).parameter("input_ownership", "cloned"),
            48,
            || std::array::from_fn(|i| Attachment::new(i, valid)),
            |input| {
                let mut fields = input.fields.clone();
                let result = validate_constraint_index_attachment(
                    &input.table,
                    &[],
                    &mut fields,
                    Some(&input.index),
                );
                (result, fields)
            },
            |input, (result, fields)| {
                let mut expected_fields = input.fields.clone();
                let expected_result = if let Some(error) = &input.expected_error {
                    Err(error.clone())
                } else {
                    expected_fields[1].constraint_index_name = Some(input.index.name.clone());
                    Ok(Some(input.index.name.clone()))
                };
                assert_eq!(result, expected_result);
                assert_eq!(fields, expected_fields);
            },
            |(result, fields)| {
                let annotation = optional_text_evidence(fields[1].constraint_index_name.as_deref());
                annotation
                    + match result {
                        Ok(name) => optional_text_evidence(name.as_deref()),
                        Err(error) => text_evidence(&error),
                    }
            },
        );
    }
}
