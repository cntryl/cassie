use std::mem::size_of;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::types::composite::{record_key, RecordValue};
use cassie_core::types::{DataType, Value};
use cassie_expressions::values::executor_semantic::record_value_key;
use cassie_expressions::values::semantic::{JsonbKey, SemanticKey, SemanticValue};
use cassie_expressions::values::semantic_index::KeyedSet;
use serde_json::json;

use super::{controls, oracles, BUDGET};
use crate::{kernel_case, measure_kernel};

pub(super) fn run(runner: &mut CassieStressRunner) {
    construction(runner);
    jsonb(runner);
    retained(runner);
}

fn construction(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case(
            "semantic_scalar_key",
            "scalar-key",
            OperationUnit::Operation,
        ),
        16,
        || {
            std::array::from_fn(|index| {
                let text = oracles::scalar_text(index);
                let expected =
                    SemanticKey::from_semantic_values(vec![SemanticValue::String(text.clone())]);
                (Value::String(text), expected)
            })
        },
        SemanticKey::single,
    );

    measure_kernel(
        runner,
        kernel_case(
            "semantic_record_key",
            "record-key",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let id = i64::try_from(index).expect("variant fits");
                let (scaled, normalized) = oracles::record_fields(index);
                let build = |value| {
                    RecordValue::anonymous(vec![
                        (Value::Int64(id), DataType::Int),
                        (Value::Json(value), DataType::Jsonb),
                    ])
                };
                (
                    (build(scaled), controls(BUDGET)),
                    record_key(&build(normalized)),
                )
            })
        },
        |(record, controls)| record_value_key(record, Some(controls)).expect("admitted record key"),
    );
}

fn jsonb(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case(
            "semantic_jsonb_text_key",
            "jsonb-text-key",
            OperationUnit::Operation,
        ),
        4,
        || {
            std::array::from_fn(|index| {
                let (text, object) = oracles::jsonb_text(index);
                let expected = JsonbKey::from_json(&object, None).expect("typed JSONB key oracle");
                ((text, controls(BUDGET)), expected)
            })
        },
        |(text, controls)| {
            JsonbKey::from_text(text, Some(controls)).expect("admitted JSONB text key")
        },
    );

    measure_kernel(
        runner,
        kernel_case(
            "semantic_jsonb_key_set",
            "jsonb-set-probe",
            OperationUnit::Operation,
        ),
        32,
        || {
            std::array::from_fn(|index| {
                let controls = controls(BUDGET);
                let mut set = KeyedSet::new(Some(&controls)).expect("admitted semantic index");
                for value in 0..16 {
                    let indexed = JsonbKey::from_json(
                        &json!({"z": [null, "café"], "a": value}),
                        Some(&controls),
                    )
                    .expect("admitted indexed JSONB key");
                    assert!(set.insert(indexed).expect("admitted distinct key"));
                }
                let expected = index.is_multiple_of(2);
                let value = if expected { index } else { index + 16 };
                let text = format!(r#"{{"a":{value}.00,"z":[null,"caf\u00e9"]}}"#);
                let key =
                    JsonbKey::from_text(&text, Some(&controls)).expect("admitted JSONB lookup key");
                ((set, key), expected)
            })
        },
        |(set, key)| set.contains(key),
    );
}

fn retained(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case(
            "semantic_estimate_nested",
            "retained-key",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let depth = index + 3;
                let text = oracles::scalar_text(index);
                let bytes =
                    oracles::key_retained_bytes(depth, text.len(), size_of::<SemanticValue>());
                let mut value = SemanticValue::String(text);
                for _ in 0..depth {
                    value = SemanticValue::Array(vec![value]);
                }
                let key = SemanticKey::from_semantic_values(vec![value]);
                ((key, controls(BUDGET)), (bytes, 0))
            })
        },
        |(key, controls)| {
            let estimate = key
                .estimated_bytes_controlled(controls)
                .expect("admitted key estimate");
            (estimate, controls.current_query_memory_bytes())
        },
    );
}
