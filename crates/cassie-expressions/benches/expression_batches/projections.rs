use std::{cmp::Ordering, time::Instant};

use cassie_bench_support::stress::CassieStressRunner;
use cassie_core::types::extended::{numeric::Numeric, temporal::default_session, ExtendedType};
use cassie_core::types::Value;
use cassie_expressions::eval::number_format::to_number;
use cassie_expressions::json::{containment_number, document};
use cassie_expressions::like::like_matches;
use cassie_expressions::values::{context::parse_text_with_controls, semantic::compare_values};

use super::{controls, oracles, released_peak, Batch, QUERY_BUDGET_BYTES};

pub(super) fn run(runner: &mut CassieStressRunner) {
    for (scale, rows, invocations) in [("64-mixed", 64, 32), ("512-mixed", 512, 4)] {
        let batch = Batch {
            workload: "expression_numeric_projection",
            scale,
            rows,
            outputs: rows / 2,
            invocations,
        };
        run_numeric(runner, &batch);
    }
    for (scale, rows, invocations) in [("32-json", 32, 16), ("256-json", 256, 4)] {
        let batch = Batch {
            workload: "expression_json_projection",
            scale,
            rows,
            outputs: rows / 2,
            invocations,
        };
        run_json(runner, &batch);
    }
    run_temporal(runner);
}

type NumericInput = (&'static str, Option<(&'static str, &'static str)>);

fn run_numeric(runner: &mut CassieStressRunner, batch: &Batch) {
    let case = batch.case();
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let variants = [
        ("skip", Some(("untouched", "999"))),
        ("sale-null", None),
        ("sale-a", Some(("125.25+", "999D99S"))),
        ("sale-b", Some(("125.25-", "999.99S"))),
        ("ignore", Some(("untouched", "999"))),
        ("sale-null", None),
        ("sale-é", Some(("XLIX", "RN"))),
        ("sale-é", Some(("€(125.25)", "999D99PR"))),
    ];
    let inputs: Vec<_> = variants.into_iter().cycle().take(batch.rows).collect();
    oracles::should_project_in_input_order(
        || oracles::expected_numeric(batch.rows),
        || {
            let output = project_numeric(&inputs)
                .into_iter()
                .map(|(ordinal, amount)| (ordinal, amount.to_string()))
                .collect();
            (output, None)
        },
        false,
    );
    batch.run(runner, case, started, || (project_numeric(&inputs), None));
}

fn project_numeric(inputs: &[NumericInput]) -> Vec<(usize, Numeric)> {
    inputs
        .iter()
        .enumerate()
        .filter_map(|(ordinal, (label, input))| {
            if !like_matches(label, "sale-%").expect("valid LIKE pattern") {
                return None;
            }
            let (amount, template) = (*input)?;
            Some((
                ordinal,
                to_number(amount, template).expect("valid selected amount"),
            ))
        })
        .collect()
}

fn run_json(runner: &mut CassieStressRunner, batch: &Batch) {
    let case = batch.case();
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let variants = [
        r#"{"meta":{"amount":125.25,"label":"direct"},"items":[1,2]}"#,
        r#"{"items":[],"meta":{"label":"scaled","amount":12525e-2}}"#,
        r#"{"meta":{"amount":125.26,"label":"mismatch"}}"#,
        r#"{"meta":{"label":"missing"}}"#,
        r#"{"meta":{"label":"direct","amount":125.250},"items":[]}"#,
        r#"{"meta":{"amount":1.2525e2,"label":"scaled"}}"#,
        r#"{"meta":{"amount":-125.25,"label":"negative"}}"#,
        r#"{"meta":{"amount":null,"label":"null"}}"#,
    ];
    let inputs: Vec<_> = variants.into_iter().cycle().take(batch.rows).collect();
    let evaluate = || project_json(&inputs);
    oracles::should_project_in_input_order(|| oracles::expected_json(batch.rows), evaluate, true);
    batch.run(
        runner,
        case.parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string()),
        started,
        evaluate,
    );
}

fn project_json(inputs: &[&str]) -> (Vec<(usize, String)>, Option<u64>) {
    let controls = controls();
    let output = inputs
        .iter()
        .enumerate()
        .filter_map(|(ordinal, input)| {
            let meta = document::object_field(input, "meta").expect("fixture JSON object")?;
            let amount = document::object_field(meta.get(), "amount").expect("meta object")?;
            if amount.get() == "null"
                || !containment_number::equal(amount.get(), "125.25", &controls)
                    .expect("compare finite JSON number")
            {
                return None;
            }
            let label = document::object_field(meta.get(), "label")
                .expect("meta object")
                .expect("selected label");
            Some((
                ordinal,
                document::format_value(&label).expect("format JSON text"),
            ))
        })
        .collect();
    (output, Some(released_peak(&controls)))
}

fn run_temporal(runner: &mut CassieStressRunner) {
    let batch = Batch {
        workload: "expression_temporal_projection",
        scale: "128-temporal",
        rows: 128,
        outputs: 64,
        invocations: 8,
    };
    let case = batch.case();
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let variants = [
        Some("2025-01-01 00:00:00+00"),
        Some("2025-01-01 05:30:00.001+05:30"),
        Some("2024-12-31 18:59:59.999-05"),
        None,
    ];
    let inputs: Vec<_> = variants.into_iter().cycle().take(batch.rows).collect();
    let kind = ExtendedType::TimestampTz { precision: None };
    let boundary = Value::Typed(
        kind.parse_text_in("2025-01-01 00:00:00+00", default_session())
            .expect("valid boundary"),
    );
    let evaluate = || project_temporal(&inputs, &boundary);
    oracles::should_project_in_input_order(
        || oracles::expected_temporal(batch.rows),
        evaluate,
        true,
    );
    batch.run(
        runner,
        case.parameter("query_budget_bytes", QUERY_BUDGET_BYTES.to_string()),
        started,
        evaluate,
    );
}

fn project_temporal(inputs: &[Option<&str>], boundary: &Value) -> (Vec<usize>, Option<u64>) {
    let controls = controls();
    let kind = ExtendedType::TimestampTz { precision: None };
    let output = inputs
        .iter()
        .enumerate()
        .filter_map(|(ordinal, input)| {
            let timestamp = parse_text_with_controls(kind, (*input)?, default_session(), &controls)
                .expect("valid temporal input");
            (compare_values(&Value::Typed(timestamp), boundary) != Ordering::Less)
                .then_some(ordinal)
        })
        .collect();
    (output, Some(released_peak(&controls)))
}
