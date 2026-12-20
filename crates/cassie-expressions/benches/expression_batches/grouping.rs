use std::time::Instant;

use cassie_bench_support::stress::CassieStressRunner;
use cassie_core::types::extended::numeric;
use cassie_core::types::{DataType, SqlArray, TypedValue, Value};
use cassie_expressions::values::array::{parse_sql_text_array, ParsedTextArrayElement};
use cassie_expressions::values::semantic::{JsonbKey, SemanticKey, SemanticValue};
use cassie_expressions::values::semantic_index::KeyedMap;
use cassie_runtime::controls::QueryExecutionControls;

use super::{controls, oracles, released_peak, Batch, QUERY_BUDGET_BYTES};

pub(super) fn run(runner: &mut CassieStressRunner) {
    for (scale, rows, invocations, controlled) in [
        ("64-keys", 64, 16, false),
        ("1024-keys", 1024, 2, false),
        ("256-controlled-keys", 256, 4, true),
    ] {
        let batch = Batch {
            workload: "expression_semantic_grouping",
            scale,
            rows,
            outputs: rows / 8,
            invocations,
        };
        run_groups(runner, &batch, controlled);
    }
}

struct GroupInput {
    group: usize,
    number: Value,
    json: &'static str,
    array: &'static str,
}

fn run_groups(runner: &mut CassieStressRunner, batch: &Batch, controlled: bool) {
    let mut case = batch.case();
    if !runner.is_enabled(&case) {
        return;
    }
    if controlled {
        case = case.parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string());
    }
    let started = Instant::now();
    let inputs: Vec<_> = (0..batch.rows)
        .map(|ordinal| {
            let group = batch.outputs - 1 - ordinal % batch.outputs;
            group_input(group, !(ordinal / batch.outputs).is_multiple_of(2))
        })
        .collect();
    let evaluate = || {
        let controls = controlled.then(controls);
        let groups = group_rows(&inputs, controls.as_ref());
        (groups, controls.as_ref().map(released_peak))
    };
    oracles::should_project_in_input_order(
        || oracles::expected_groups(batch.outputs),
        evaluate,
        controlled,
    );
    batch.run(runner, case, started, evaluate);
}

fn group_input(group: usize, alternate: bool) -> GroupInput {
    let number = i64::try_from(group / 4).expect("group number fits BIGINT");
    let number = if alternate {
        Value::Typed(TypedValue::Numeric(
            numeric::parse_text(&format!("{number}.000")).expect("scaled group number"),
        ))
    } else {
        Value::Int64(number)
    };
    let json = match (group % 4 < 2, alternate) {
        (true, false) => r#"{"amount":1,"flags":[true,null]}"#,
        (true, true) => r#"{"flags":[true,null],"amount":1.00}"#,
        (false, false) => r#"{"amount":2,"flags":[true,null]}"#,
        (false, true) => r#"{"flags":[true,null],"amount":2e0}"#,
    };
    let array = match (group.is_multiple_of(2), alternate) {
        (true, false) => "[0:2]={7,NULL,9}",
        (true, true) => "[0:2]={ 7 , NULL , 9 }",
        (false, false) => "[0:2]={8,NULL,9}",
        (false, true) => "[0:2]={ 8 , NULL , 9 }",
    };
    GroupInput {
        group,
        number,
        json,
        array,
    }
}

fn group_rows(
    inputs: &[GroupInput],
    controls: Option<&QueryExecutionControls>,
) -> Vec<(usize, usize)> {
    let mut groups = KeyedMap::new(controls).expect("semantic group map");
    for input in inputs {
        let key = semantic_key(input, controls);
        let (group, count) = groups.entry(key).expect("semantic entry").or_default();
        *group = input.group;
        *count += 1;
    }
    groups
        .into_sorted_entries()
        .expect("ordered semantic groups")
        .into_iter()
        .map(|(_, group)| group)
        .collect()
}

fn semantic_key(input: &GroupInput, controls: Option<&QueryExecutionControls>) -> SemanticKey {
    let parsed = parse_sql_text_array(input.array, &DataType::BigInt, |_| {
        Err("unexpected BYTEA in BIGINT array".to_owned())
    })
    .expect("SQL BIGINT array");
    let elements = parsed
        .flat_elements
        .into_iter()
        .map(|element| match element {
            ParsedTextArrayElement::SqlNull => Value::Null,
            ParsedTextArrayElement::Value(value) => {
                Value::Int64(value.as_i64().expect("BIGINT element"))
            }
        })
        .collect();
    let array = Value::Array(SqlArray::new(parsed.dimensions, elements).expect("SQL array shape"));
    SemanticKey::from_semantic_values(vec![
        SemanticValue::from_value(&input.number),
        SemanticValue::Jsonb(
            JsonbKey::from_text(input.json, controls).expect("semantic JSONB key"),
        ),
        SemanticValue::from_value(&array),
    ])
}
