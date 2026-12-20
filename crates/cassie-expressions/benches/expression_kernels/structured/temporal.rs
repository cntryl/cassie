use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::types::extended::temporal::{self, TemporalSession};
use cassie_core::types::extended::ExtendedType;
use cassie_core::types::{TypedValue, Value};
use cassie_expressions::{interval_template, values::context};
use cassie_runtime::CassieError;

use super::{controls, oracles, BUDGET};
use crate::{kernel_case, measure_kernel};

const TIMESTAMPTZ: ExtendedType = ExtendedType::TimestampTz { precision: None };

pub(super) fn run(runner: &mut CassieStressRunner) {
    timestamp(runner);
    interval(runner);
    controls_cases(runner);
}

fn timestamp(runner: &mut CassieStressRunner) {
    let utc = TemporalSession::default();
    let shifted = TemporalSession {
        zone: temporal::zone::fixed_zone(3600),
        ..TemporalSession::default()
    };
    measure_kernel(
        runner,
        kernel_case(
            "temporal_controlled_timestamp",
            "explicit-zone",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let second = i64::try_from(index).expect("variant fits");
                let input = format!("2000-01-01 02:00:{second:02}+02:00");
                ((input, controls(BUDGET)), oracles::utc_second(second))
            })
        },
        |(input, controls)| {
            context::parse_text_with_controls(TIMESTAMPTZ, input, &utc, controls)
                .expect("timestamp with explicit offset")
        },
    );

    measure_kernel(
        runner,
        kernel_case(
            "temporal_controlled_session_cast",
            "session-zone",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let second = i64::try_from(index).expect("variant fits");
                let input = Value::String(format!("2000-01-01 01:00:{second:02}.123456"));
                let expected = TypedValue::TimestampTz(second * 1_000_000 + 123_000);
                ((input, controls(BUDGET)), expected)
            })
        },
        |(input, controls)| {
            context::cast_from_with_controls(
                ExtendedType::TimestampTz { precision: Some(3) },
                input,
                &shifted,
                controls,
            )
            .expect("session timestamp cast at millisecond precision")
        },
    );
}

fn interval(runner: &mut CassieStressRunner) {
    let session = TemporalSession::default();
    measure_kernel(
        runner,
        kernel_case(
            "temporal_controlled_interval",
            "interval-input",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let index = i32::try_from(index).expect("variant fits");
                let input = format!(
                    "{} mons {} days {} seconds",
                    index + 1,
                    index + 2,
                    index + 3
                );
                ((input, controls(BUDGET)), oracles::interval_value(index))
            })
        },
        |(input, controls)| {
            context::parse_text_with_controls(
                ExtendedType::Interval { typmod: -1 },
                input,
                &session,
                controls,
            )
            .expect("typed interval")
        },
    );

    measure_kernel(
        runner,
        kernel_case(
            "temporal_interval_template",
            "interval-template",
            OperationUnit::Operation,
        ),
        8,
        || oracles::INTERVAL_TEMPLATES.map(|(input, invalid)| ((input, controls(BUDGET)), invalid)),
        |(input, controls)| {
            interval_template::invalid(input, || controls.check_interruption())
                .expect("uninterrupted interval format scan")
        },
    );
}

fn controls_cases(runner: &mut CassieStressRunner) {
    let session = TemporalSession::default();
    measure_kernel(
        runner,
        kernel_case(
            "temporal_controlled_resource_limit",
            "temporal-budget",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let second = i64::try_from(index).expect("variant fits");
                let input = format!("2000-01-01 00:00:{second:02} UTC");
                let required =
                    temporal::tokens::tokenization_memory_bound(&input).expect("finite input");
                let (budget, expected) = if index.is_multiple_of(2) {
                    (required, Ok(oracles::utc_second(second)))
                } else {
                    (required - 1, Err(()))
                };
                ((input, controls(budget)), (expected, 0))
            })
        },
        |(input, controls)| {
            let result =
                match context::parse_text_with_controls(TIMESTAMPTZ, input, &session, controls) {
                    Ok(value) => Ok(value),
                    Err(CassieError::ResourceLimit(_)) => Err(()),
                    Err(error) => panic!("unexpected timestamp error: {error}"),
                };
            (result, controls.current_query_memory_bytes())
        },
    );

    measure_kernel(
        runner,
        kernel_case(
            "temporal_parameter_session_fallback",
            "parameter-zones",
            OperationUnit::Operation,
        ),
        8,
        || {
            std::array::from_fn(|index| {
                let second = i64::try_from(index).expect("variant fits");
                let local = format!("2000-01-01 00:00:{second:02}");
                let (input, expected) = if index.is_multiple_of(2) {
                    (format!("{local}+00:00"), Some(oracles::utc_second(second)))
                } else {
                    (local, None)
                };
                ((input, controls(BUDGET)), expected)
            })
        },
        |(input, controls)| {
            context::parameter_from_text_with_controls(TIMESTAMPTZ, input, controls)
                .expect("admitted parameter parsing")
                .map(|value| value.expect("valid timestamp parameter"))
        },
    );
}
