use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_maintenance::projections::identity::{definition_fingerprint, deterministic_row_id};
use cassie_maintenance::retention::{failure_progress, window};
use cassie_maintenance::rollups::aggregate_type::aggregate_result_type;
use cassie_maintenance::rollups::definition::{ensure_current_format, same_definition};
use cassie_maintenance::rollups::incremental::fallback_reason;
use cassie_maintenance::rollups::output::AggregateColumn;

use super::{
    duration_oracles as duration, projection_hotpath_oracles as projection,
    retention_failure_oracle as retention, rollup_fixture, rollup_hotpath_oracles as rollup,
};

const OWNER: &str = "tier1_hotpath_maintenance";
const ROUNDS: usize = 64;

pub fn run(runner: &mut CassieStressRunner) {
    durations(runner);
    timestamps(runner);
    retention_failure_progress(runner);
    rollup_expressions(runner);
    rollup_identity(runner);
    rollup_metadata(runner);
    projection_metadata(runner);
}

fn durations(runner: &mut CassieStressRunner) {
    for (scale, inputs) in duration::DURATIONS {
        let case = kernel("maintenance_duration", scale, OperationUnit::Text);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            duration::should_parse_exact_duration_or_diagnostic(&inputs);
            measure(runner, case, start, &inputs, |(input, _)| {
                let parsed = window::parse_duration(input).map(time::Duration::whole_seconds);
                numeric_result(parsed)
            });
        }
    }
}

fn timestamps(runner: &mut CassieStressRunner) {
    let parse = kernel("maintenance_timestamp", "parse", OperationUnit::Operation);
    if runner.is_enabled(&parse) {
        let start = Instant::now();
        duration::should_parse_exact_utc_microseconds();
        measure(runner, parse, start, &duration::TIMESTAMPS, |(input, _)| {
            numeric_result(window::parse_timestamp(input).and_then(window::micros))
        });
    }
    let convert = kernel("maintenance_timestamp", "convert", OperationUnit::Operation);
    if runner.is_enabled(&convert) {
        let start = Instant::now();
        duration::should_preserve_microsecond_precision_and_saturate_pre_epoch_millis();
        measure(
            runner,
            convert,
            start,
            &duration::CONVERSIONS,
            |(input, _)| {
                let time = window::from_micros(*input).expect("convert a supported timestamp");
                let micros = window::micros(time).expect("convert a supported timestamp to micros");
                let millis = window::millis(time);
                (1, unsigned(micros) ^ millis)
            },
        );
    }
    let cutoff = kernel("maintenance_timestamp", "cutoff", OperationUnit::Operation);
    if runner.is_enabled(&cutoff) {
        let start = Instant::now();
        duration::should_distinguish_duration_overflow_and_timestamp_underflow();
        let inputs = duration::CUTOFFS.map(|(instant, (duration, _))| {
            (
                window::from_micros(instant).expect("valid cutoff input"),
                duration,
            )
        });
        measure(runner, cutoff, start, &inputs, |(instant, duration)| {
            numeric_result(window::delete_before(*instant, duration).and_then(window::micros))
        });
    }
}

fn retention_failure_progress(runner: &mut CassieStressRunner) {
    let case = kernel(
        "maintenance_retention_progress",
        "failure-merge",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let inputs = retention::INPUTS;
        retention::should_retain_only_progress_owned_by_the_current_or_matching_failed_window();
        measure(runner, case, start, &inputs, |input| {
            let result = black_box(failure_progress(input.clone()));
            (
                u64::from(result.cutoff_us.is_some()),
                result.cutoff_us.map_or(0, unsigned)
                    ^ result
                        .duration
                        .as_ref()
                        .map_or(0, |duration| count(duration.len())),
            )
        });
    }
}

fn rollup_expressions(runner: &mut CassieStressRunner) {
    for (scale, cases) in rollup::EXPRESSIONS {
        let case = kernel("maintenance_rollup_expression", scale, OperationUnit::Text);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fixtures =
                cases.map(|(source, canonical)| rollup::ExpressionFixture::new(source, canonical));
            let aggregate = scale == "aggregate";
            for fixture in &fixtures {
                fixture.should_preserve_canonical_sql_and_parse_back(aggregate);
            }
            measure(runner, case, start, &fixtures, |fixture| {
                string_result(fixture.format(aggregate))
            });
        }
    }
}

fn rollup_identity(runner: &mut CassieStressRunner) {
    let case = kernel(
        "maintenance_rollup_identity",
        "daily-buckets",
        OperationUnit::Key,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let meta = rollup_fixture::rollup();
        rollup::should_match_full_refresh_row_identity_across_the_epoch(&meta);
        measure(
            runner,
            case,
            start,
            &rollup::IDENTITIES,
            |(seconds, _, _, partition, _)| {
                string_result(rollup::identity(&meta, *seconds, partition))
            },
        );
    }
}

fn rollup_metadata(runner: &mut CassieStressRunner) {
    let definition = kernel(
        "maintenance_rollup_metadata",
        "definition",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&definition) {
        let start = Instant::now();
        let meta = rollup_fixture::rollup();
        let variants = rollup::definition_variants(&meta);
        rollup::should_compare_definition_fields_and_ignore_refresh_progress(&meta, &variants);
        measure(runner, definition, start, &variants, |variant| {
            let verified = black_box(ensure_current_format(variant));
            let matches = same_definition(&meta, variant);
            (u64::from(matches), u64::from(verified.is_ok()))
        });
    }
    let result_type = kernel(
        "maintenance_rollup_metadata",
        "result-type",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&result_type) {
        let start = Instant::now();
        rollup::should_resolve_result_types_for_supported_aggregate_inputs();
        measure(
            runner,
            result_type,
            start,
            &rollup::TYPES,
            |(name, argument, _)| {
                let result = black_box(aggregate_result_type(name, argument.clone()));
                (1, u64::from(result == cassie_core::types::DataType::BigInt))
            },
        );
    }
    let gates = kernel(
        "maintenance_rollup_metadata",
        "refresh-gate",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&gates) {
        let start = Instant::now();
        rollup::should_only_admit_incremental_refresh_at_the_expected_generation();
        measure(runner, gates, start, &rollup::GATES, |(check, _)| {
            let result = black_box(fallback_reason(*check));
            (
                u64::from(result.is_none()),
                result.map_or(0, |reason| count(reason.as_str().len())),
            )
        });
    }
    rollup_ordering(runner);
}

fn rollup_ordering(runner: &mut CassieStressRunner) {
    let case = kernel(
        "maintenance_rollup_metadata",
        "ordering",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let orders = rollup::order_columns();
        let columns = [
            ("count:*", "n"),
            ("sum:amount", "total"),
            ("min:amount", "low"),
            ("max:amount", "high"),
        ]
        .map(|(signature, alias)| AggregateColumn {
            signature: signature.to_owned(),
            alias,
        });
        rollup::should_map_only_matching_rollup_outputs(&orders, &columns);
        measure(runner, case, start, &orders, |(order, _)| {
            let column = black_box(rollup::stored_column(order, &columns));
            (
                u64::from(column.is_some()),
                column.map_or(0, |alias| count(alias.len())),
            )
        });
    }
}

fn projection_metadata(runner: &mut CassieStressRunner) {
    let manifest = kernel(
        "maintenance_projection_metadata",
        "manifest-checks",
        OperationUnit::Operation,
    );
    if runner.is_enabled(&manifest) {
        let start = Instant::now();
        let inputs = projection::manifests();
        projection::should_describe_only_the_first_manifest_mismatch(&inputs);
        measure(runner, manifest, start, &inputs, |(manifest, _, _)| {
            let (matches, status) = black_box(projection::manifest_match(manifest));
            (u64::from(matches), count(status.len()))
        });
    }
    let identity = kernel(
        "maintenance_projection_identity",
        "row-and-definition",
        OperationUnit::Key,
    );
    if runner.is_enabled(&identity) {
        let start = Instant::now();
        let rows = projection::rows();
        projection::should_preserve_projection_identity_case_payload_and_position(&rows);
        let inputs: [_; 4] =
            std::array::from_fn(|index| (index, projection::QUERIES[index], &rows[index]));
        measure(runner, identity, start, &inputs, |(index, query, row)| {
            let key = black_box(deterministic_row_id(*index, row));
            let fingerprint = black_box(definition_fingerprint(query));
            (u64::from(!key.is_empty()), fingerprint ^ count(key.len()))
        });
    }
}

fn kernel(workload: &str, scale: &str, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Kernel,
            0,
            format!("{OWNER}/{workload}/{scale}"),
        ),
        unit,
    )
}

fn measure<T, const N: usize>(
    runner: &mut CassieStressRunner,
    case: StressCase,
    start: Instant,
    inputs: &[T; N],
    mut operation: impl FnMut(&T) -> (u64, u64),
) {
    let case = case
        .parameter("input_variants", N.to_string())
        .metadata(
            "setup_time_ns",
            start.elapsed().as_nanos().max(1).to_string(),
        )
        .metadata("validated_micro", "true")
        .metadata("micro_validation", "varied_inputs_accumulated_output");
    runner.measure_micro_batch(case, count(N * ROUNDS), || {
        let mut cardinality = 0;
        let mut witness = 0_u64;
        for _ in 0..ROUNDS {
            for input in black_box(inputs) {
                let (produced, observed) = operation(black_box(input));
                cardinality += produced;
                witness = witness.wrapping_add(observed);
            }
        }
        black_box(witness);
        cardinality
    });
}

fn numeric_result(result: Result<i64, String>) -> (u64, u64) {
    match black_box(result) {
        Ok(number) => (1, unsigned(number)),
        Err(diagnostic) => (0, count(diagnostic.len())),
    }
}

fn string_result(result: Result<String, String>) -> (u64, u64) {
    match black_box(result) {
        Ok(value) => (1, count(value.len())),
        Err(diagnostic) => (0, count(diagnostic.len())),
    }
}

fn count(value: usize) -> u64 {
    u64::try_from(value).expect("bounded observation fits u64")
}

fn unsigned(number: i64) -> u64 {
    u64::from_ne_bytes(number.to_ne_bytes())
}
