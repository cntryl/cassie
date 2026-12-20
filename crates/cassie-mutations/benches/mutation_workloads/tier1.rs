use std::collections::HashSet;
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::types::Value;
use cassie_mutations::write::array_assignment::{set_array_element, stored_array};
use cassie_mutations::write::referential_action::ForeignKeyAction;
use cassie_mutations::InsertValue;
use serde_json::json;

use super::{assignments, count, kernel, micro, payload, policy, references};

pub(super) fn run(runner: &mut CassieStressRunner) {
    insert_payloads(runner);
    excluded_arguments(runner);
    conflicts(runner);
    returning_types(runner);
    equality_predicates(runner);
    array_elements(runner);
    foreign_key_actions(runner);
}

fn insert_payloads(runner: &mut CassieStressRunner) {
    for (scale, width, rejected_cell) in [
        ("success", 8, None),
        ("early-error", 64, Some(2)),
        ("late-error", 64, Some(63)),
    ] {
        let case = kernel("mutation_insert_payload", scale, OperationUnit::Row);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fields = payload::schema(width);
            let variants = (0..4)
                .map(|ordinal| {
                    let mut cells = payload::row(width, ordinal, true);
                    if let Some(rejected) = rejected_cell {
                        cells[rejected] =
                            InsertValue::UnknownLiteral(Value::String(format!("invalid{ordinal}")));
                        assert_eq!(
                            payload::build(&fields, &cells),
                            Err("integer encoding failed")
                        );
                    } else {
                        payload::should_preserve_insert_payload_shape(
                            &fields, &cells, ordinal, true,
                        );
                    }
                    cells
                })
                .collect::<Vec<_>>();
            if rejected_cell.is_some() {
                payload::should_preserve_payload_callback_order_on_refusal();
            }
            micro(
                runner,
                case.parameter("fields_per_row", width.to_string()),
                start,
                &variants,
                |cells| u64::from(black_box(payload::build(&fields, cells)).is_ok()),
            );
        }
    }
}

fn excluded_arguments(runner: &mut CassieStressRunner) {
    for (scale, width, dense) in [
        ("8-fields", 8, true),
        ("64-dense", 64, true),
        ("64-sparse", 64, false),
    ] {
        let case = kernel("mutation_excluded", scale, OperationUnit::Row);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fields = payload::schema(width);
            let variants = (0..4)
                .map(|ordinal| {
                    let cells = payload::row(width, ordinal, dense);
                    let object = payload::payload_with_extra(&fields, &cells, ordinal);
                    payload::should_preserve_exact_excluded_names(
                        &fields, &object, ordinal, dense, true,
                    );
                    object
                })
                .collect::<Vec<_>>();
            payload::should_decode_the_first_exact_excluded_field();
            micro(
                runner,
                case.parameter("fields_per_row", width.to_string()),
                start,
                &variants,
                |object| u64::from(!black_box(payload::excluded(object, &fields)).is_empty()),
            );
        }
    }
}

fn conflicts(runner: &mut CassieStressRunner) {
    let case = kernel(
        "mutation_conflict",
        "all-outcomes",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let cases = policy::conflict_cases();
        let affected = HashSet::from(["already".to_owned()]);
        policy::should_classify_each_conflict(&cases, &affected);
        micro(runner, case, start, &cases, |input| {
            u64::from(black_box(input.evaluate(&affected)).is_ok())
        });
    }
}

fn returning_types(runner: &mut CassieStressRunner) {
    let case = kernel("mutation_returning", "8-types", OperationUnit::Statement);
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let fields = payload::schema(8);
        let names = policy::returning_names(fields.len());
        let names = names.each_ref().map(String::as_str);
        policy::should_resolve_exact_and_qualified_returning_types(&fields, &names);
        let variants = std::array::from_fn::<_, 4, _>(|ordinal| {
            let mut names = names;
            names.rotate_left(ordinal);
            names
        });
        micro(runner, case, start, &variants, |names| {
            u64::from(!black_box(policy::returning(&fields, names)).is_empty())
        });
    }
}

fn equality_predicates(runner: &mut CassieStressRunner) {
    let case = kernel(
        "mutation_keyed_predicate",
        "logical-shapes",
        OperationUnit::Predicate,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let cases = policy::fixture_predicates();
        policy::should_extract_ordered_non_null_equality_candidates(&cases);
        micro(runner, case, start, &cases, |input| {
            count(black_box(policy::keyed_candidates(input)).len())
        });
    }
}

fn array_elements(runner: &mut CassieStressRunner) {
    let case = kernel(
        "mutation_array_assignment",
        "element-branches",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        assignments::should_reject_invalid_array_assignments();
        let array = stored_array(Some(&json!([1, 2, 3])), false).unwrap();
        let indices = [1, -1, 6, i32::MAX];
        for &index in &indices[..3] {
            let mut copy = array.clone();
            set_array_element(&mut copy, index, Value::Int64(9)).unwrap();
            assert_eq!(copy.dimensions()[0].lower_bound, index.min(1));
            assert_eq!(copy.dimensions()[0].length, index.max(3) - index.min(1) + 1);
            let slot = usize::try_from(index - index.min(1)).unwrap();
            assert_eq!(copy.elements()[slot], Value::Int64(9));
        }
        micro(runner, case, start, &indices, |index| {
            let mut array = array.clone();
            let outcome = set_array_element(&mut array, *index, Value::Int64(9));
            black_box(array);
            u64::from(outcome.is_ok())
        });
    }
}

fn foreign_key_actions(runner: &mut CassieStressRunner) {
    let case = kernel(
        "mutation_referential_action",
        "keywords",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        references::should_resolve_foreign_key_actions();
        let default = json!({"target": 4});
        micro(runner, case, start, &references::ACTIONS, |raw| {
            let action = ForeignKeyAction::parse(*raw);
            let value = black_box(action.update_value(Some(&default)));
            u64::from(value.is_null() || value.is_object())
        });
    }
}
