use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_expressions::json::{containment_number, document, equality, mutation_paths};
use cassie_expressions::json_unique_keys;
use serde_json::value::RawValue;

use super::{controls, oracles, BUDGET};
use crate::{kernel_case, measure_kernel};

#[derive(Debug)]
struct RawField(Option<Box<RawValue>>);

impl PartialEq for RawField {
    fn eq(&self, other: &Self) -> bool {
        raw_text(self.0.as_deref()) == raw_text(other.0.as_deref())
    }
}

fn raw_text(value: Option<&RawValue>) -> Option<&str> {
    value.map(RawValue::get)
}

#[derive(Debug)]
struct RawArray(Vec<Box<RawValue>>);

impl PartialEq for RawArray {
    fn eq(&self, other: &Self) -> bool {
        self.0
            .iter()
            .map(|value| value.get())
            .eq(other.0.iter().map(|value| value.get()))
    }
}

fn raw(text: &str) -> Box<RawValue> {
    RawValue::from_string(text.to_owned()).expect("valid benchmark JSON token")
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    comparison(runner);
    document_cases(runner);
    mutation_cases(runner);
}

fn comparison(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case(
            "json_nested_equality",
            "nested-json",
            OperationUnit::Comparison,
        ),
        8,
        || oracles::JSON_EQUALITY,
        |(left, right)| equality::equal(left, right),
    );

    measure_kernel(
        runner,
        kernel_case(
            "json_number_containment",
            "decimal-json",
            OperationUnit::Comparison,
        ),
        8,
        || {
            oracles::JSON_NUMBERS
                .map(|((left, right), expected)| ((left, right, controls(BUDGET)), expected))
        },
        |(left, right, controls)| {
            containment_number::equal(left, right, controls).expect("finite JSON number equality")
        },
    );
}

fn document_cases(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case("json_raw_field", "raw-field", OperationUnit::Operation),
        8,
        || oracles::FIELD_LOOKUPS.map(|(input, value)| (input, RawField(value.map(raw)))),
        |(input, field)| RawField(document::object_field(input, field).expect("raw object field")),
    );

    measure_kernel(
        runner,
        kernel_case("json_raw_array", "raw-array", OperationUnit::Operation),
        8,
        || {
            oracles::RAW_ARRAYS.map(|(input, parts)| {
                (
                    input,
                    RawArray(parts.iter().map(|part| raw(part)).collect()),
                )
            })
        },
        |input| RawArray(document::parse_array(input).expect("raw JSON array")),
    );

    measure_kernel(
        runner,
        kernel_case(
            "json_nested_format",
            "json-format",
            OperationUnit::Operation,
        ),
        8,
        || oracles::JSON_FORMAT.map(|(input, expected)| (raw(input), expected.to_owned())),
        |input| document::format_value(input).expect("formatted JSONB value"),
    );
}

fn mutation_cases(runner: &mut CassieStressRunner) {
    measure_kernel(
        runner,
        kernel_case("json_path_delete", "json-delete", OperationUnit::Operation)
            .parameter("operation_detail", "clone_then_apply"),
        8,
        || std::array::from_fn(oracles::path_delete),
        |(input, path)| {
            let mut document = input.clone();
            mutation_paths::apply(
                &mut document,
                path,
                None,
                mutation_paths::Mode::Delete,
                None,
            )
            .expect("JSONB delete path");
            document
        },
    );

    measure_kernel(
        runner,
        kernel_case("json_unique_keys", "unique-keys", OperationUnit::Operation),
        8,
        || oracles::UNIQUE_KEYS,
        |input| match json_unique_keys::validate(input) {
            Ok(()) => true,
            Err(error) => {
                assert!(error.starts_with("duplicate JSON object key value"));
                false
            }
        },
    );
}
