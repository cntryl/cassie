use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, CountedObservation, FixtureDeclaration, OperationUnit, StressCase,
};
use cassie_maintenance::projections::index_eligibility::is_eligible_unique_index;
use serde_json::json;

use super::{
    projection_decision_oracles as decisions, projection_reference_oracles as references,
    retention_oracles as retention, rollup_fixture, rollup_subsystem_oracles as rollup,
};

const OWNER: &str = "tier2_subsystem_maintenance";

pub fn run(runner: &mut CassieStressRunner) {
    retention_policies(runner);
    rollup_groups(runner);
    rollup_payloads(runner);
    rollup_admission(runner);
    projection_references(runner);
    projection_decisions(runner);
    projection_outputs(runner);
}

fn retention_policies(runner: &mut CassieStressRunner) {
    for (size, scale) in [(8, "8"), (256, "256")] {
        let case = subsystem(
            "maintenance_retention_policy",
            scale,
            size,
            OperationUnit::Operation,
        );
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fixture = (0..size).map(retention::Policy::new).collect::<Vec<_>>();
            retention::should_follow_owner_schedule_pending_and_failure_transitions(&fixture);
            retention::should_reject_invalid_next_due_and_skip_stale_relation_lookup();
            measure(runner, case, start, 32, fixture.len(), || {
                let completed = black_box(&fixture)
                    .iter()
                    .filter(|policy| {
                        matches!(
                            black_box(policy.evaluate()),
                            retention::Tick::Completed { .. }
                        )
                    })
                    .count();
                (fixture.len(), completed)
            });
        }
    }
}

fn rollup_groups(runner: &mut CassieStressRunner) {
    for (size, scale, invocations) in [
        (8, "8-groups", 32),
        (256, "256-groups", 16),
        (257, "overflow", 16),
    ] {
        let case = subsystem("maintenance_rollup_groups", scale, size, OperationUnit::Row);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let changes = rollup::changes(size);
            rollup::should_include_old_new_and_unchanged_groups_or_reject_over_cap(&changes, size);
            rollup::should_reject_invalid_images_and_reports_over_the_retained_byte_limit();
            measure(runner, case, start, invocations, changes.len(), || {
                let (groups, consumed) = black_box(rollup::determine_groups(black_box(&changes)));
                (consumed, groups.map_or(0, |groups| groups.deltas().len()))
            });
        }
    }
}

fn rollup_payloads(runner: &mut CassieStressRunner) {
    for (size, scale, invocations) in [(8, "8-rows", 32), (256, "256-rows", 16)] {
        let case = subsystem(
            "maintenance_rollup_payload",
            scale,
            size,
            OperationUnit::Row,
        );
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let meta = rollup_fixture::rollup();
            let aggregates =
                rollup::select_aggregates(&meta).expect("published incremental aggregates");
            let group = rollup::group();
            let rows = rollup::source_rows(size);
            rollup::should_compute_count_sum_min_max_and_report_precise_payload_errors(
                &meta,
                &group,
                &rows,
                &aggregates,
            );
            measure(runner, case, start, invocations, rows.len(), || {
                let payload = black_box(rollup::payload(
                    &meta,
                    &group,
                    black_box(&rows),
                    &aggregates,
                ));
                assert!(
                    payload.is_ok(),
                    "the benchmark must aggregate all declared source rows"
                );
                (rows.len(), 1)
            });
        }
    }
    let invalid = subsystem(
        "maintenance_rollup_payload",
        "invalid",
        6,
        OperationUnit::Operation,
    );
    if runner.is_enabled(&invalid) {
        let start = Instant::now();
        let meta = rollup_fixture::rollup();
        let aggregates =
            rollup::select_aggregates(&meta).expect("published incremental aggregates");
        let group = rollup::group();
        let normal = rollup::source_rows(8);
        rollup::should_compute_count_sum_min_max_and_report_precise_payload_errors(
            &meta,
            &group,
            &normal,
            &aggregates,
        );
        let failures_and_control = [
            [json!({"amount": i64::MAX}), json!({"amount": 1})],
            [json!({"amount": -2}), json!({"amount": "8"})],
            [json!({"amount": -3}), json!({"amount": null})],
        ];
        measure(
            runner,
            invalid,
            start,
            32,
            failures_and_control.len(),
            || {
                let successful = black_box(&failures_and_control)
                    .iter()
                    .filter(|rows| {
                        black_box(rollup::payload(&meta, &group, *rows, &aggregates)).is_ok()
                    })
                    .count();
                (failures_and_control.len(), successful)
            },
        );
    }
}

fn rollup_admission(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "maintenance_rollup_aggregate_admission",
        "mixed",
        16,
        OperationUnit::Operation,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let meta = rollup_fixture::rollup();
        rollup::should_map_only_supported_integer_aggregates(&meta);
        let fixtures = [
            None,
            Some("sum(DISTINCT amount)"),
            Some("sum(event)"),
            Some("sum(amount + 1)"),
        ]
        .map(|replacement| {
            let mut definition = meta.clone();
            if let Some(expression) = replacement {
                expression.clone_into(&mut definition.aggregates[1].expression);
            }
            definition
        });
        measure(runner, case, start, 32, fixtures.len(), || {
            let supported = black_box(&fixtures)
                .iter()
                .filter(|definition| black_box(rollup::select_aggregates(definition)).is_some())
                .count();
            (fixtures.len(), supported)
        });
    }
}

fn projection_references(runner: &mut CassieStressRunner) {
    for (size, scale, invocations) in [(8, "8-fields", 32), (128, "128-fields", 16)] {
        let case = subsystem(
            "maintenance_projection_references",
            scale,
            size,
            OperationUnit::Statement,
        );
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fixture = references::ReferenceFixture::new(size);
            fixture.should_find_nested_functions_deduplicated_sources_and_exact_columns(size);
            measure(runner, case, start, invocations, 1, || {
                let result = black_box(black_box(&fixture).analyze());
                (1, result.columns.len())
            });
        }
    }
}

fn projection_decisions(runner: &mut CassieStressRunner) {
    for (size, scale) in [(8, "8-versions"), (128, "128-versions")] {
        let case = subsystem(
            "maintenance_projection_decisions",
            scale,
            size,
            OperationUnit::Operation,
        );
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let names = decisions::version_names(size);
            let versions = decisions::versions(&names);
            let inputs = decisions::decisions(&versions);
            decisions::should_route_active_explicit_and_missing_versions_to_exact_repairs(
                &inputs, &versions,
            );
            decisions::should_preserve_verification_mode_components_and_plain_collection_fallback();
            measure(runner, case, start, 32, inputs.len(), || {
                let repairable = black_box(&inputs)
                    .iter()
                    .filter(|input| {
                        let result = black_box(input.evaluate());
                        result.repair.is_ok_and(|repair| repair.executable)
                    })
                    .count();
                (inputs.len(), repairable)
            });
        }
    }
}

fn projection_outputs(runner: &mut CassieStressRunner) {
    for (size, scale, invocations) in [(8, "8-output", 32), (128, "128-output", 16)] {
        let case = subsystem(
            "maintenance_projection_output",
            scale,
            size,
            OperationUnit::Operation,
        );
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fixture = references::OutputFixture::new(size);
            fixture.should_preserve_output_names_and_refuse_duplicate_or_ineligible_keys();
            measure(runner, case, start, invocations, 2, || {
                let accepted = black_box([false, true])
                    .into_iter()
                    .filter(|duplicate| {
                        let result = black_box(black_box(&fixture).rename(*duplicate));
                        let eligible =
                            is_eligible_unique_index(true, true, black_box(size), 0, *duplicate);
                        result.is_ok() && eligible
                    })
                    .count();
                (2, accepted)
            });
        }
    }
}

fn subsystem(workload: &str, scale: &str, rows: usize, unit: OperationUnit) -> StressCase {
    StressCase::new(workload, scale).runtime_contract(
        FixtureDeclaration::new(
            FixtureClass::Subsystem,
            rows,
            format!("{OWNER}/{workload}/{scale}"),
        ),
        unit,
    )
}

fn measure(
    runner: &mut CassieStressRunner,
    case: StressCase,
    start: Instant,
    invocations: usize,
    operations: usize,
    mut execute: impl FnMut() -> (usize, usize),
) {
    let case = case
        .parameter("fixture_invocations_per_sample", invocations.to_string())
        .parameter("operations_per_invocation", operations.to_string())
        .metadata(
            "setup_time_ns",
            start.elapsed().as_nanos().max(1).to_string(),
        );
    runner.measure_counted(case, || {
        let mut completed = 0;
        let mut results = 0;
        for _ in 0..invocations {
            let (attempted, produced) = execute();
            completed += attempted;
            results += produced;
        }
        Sample { completed, results }
    });
}

struct Sample {
    completed: usize,
    results: usize,
}

impl CountedObservation for Sample {
    fn completed_operations(&self) -> u64 {
        u64::try_from(self.completed).expect("bounded operation count fits u64")
    }

    fn result_cardinality(&self) -> u64 {
        u64::try_from(self.results).expect("bounded result count fits u64")
    }

    fn candidate_count(&self) -> Option<u64> {
        None
    }

    fn peak_query_memory_bytes(&self) -> Option<u64> {
        None
    }

    fn finish_sample(self) {}
}
