use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_mutations::insert_source::{insert_source_width, validate_insert_source_rows};
use cassie_sql::ast::InsertOverriding;

use super::{assignments, counted, payload, policy, references, subsystem, Sample};

pub(super) fn run(runner: &mut CassieStressRunner) {
    insert_excluded_batches(runner);
    source_identity_batches(runner);
    keyed_returning(runner);
    array_updates(runner);
    truncate_closures(runner);
    reference_proofs(runner);
}

fn insert_excluded_batches(runner: &mut CassieStressRunner) {
    for (scale, size, width, dense, invocations) in [
        ("8-rows", 8, 8, true, 32),
        ("32-wide-dense", 32, 128, true, 16),
        ("128-wide-sparse", 128, 128, false, 16),
    ] {
        let case = subsystem("mutation_insert_excluded", scale, size, OperationUnit::Row);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fields = payload::schema(width);
            let rows = (0..size)
                .map(|ordinal| payload::row(width, ordinal, dense))
                .collect::<Vec<_>>();
            for (ordinal, row) in rows.iter().enumerate() {
                payload::should_preserve_insert_payload_shape(&fields, row, ordinal, dense);
                let proposed = payload::build(&fields, row).unwrap();
                payload::should_preserve_exact_excluded_names(
                    &fields, &proposed, ordinal, dense, false,
                );
            }
            counted(
                runner,
                case.parameter("fields_per_row", width.to_string()),
                start,
                invocations,
                size,
                || {
                    let mut results = 0;
                    for row in black_box(&rows) {
                        let proposed =
                            payload::build(&fields, row).expect("expected insert payload");
                        let arguments = black_box(payload::excluded(&proposed, &fields));
                        results += usize::from(!arguments.is_empty());
                    }
                    Sample::new(rows.len(), results)
                },
            );
        }
    }
}

fn source_identity_batches(runner: &mut CassieStressRunner) {
    for (scale, size, invocations) in [("source-8", 8, 32), ("source-128", 128, 16)] {
        let case = subsystem("mutation_source_identity", scale, size, OperationUnit::Row);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let schema = policy::source_schema();
            let insert = policy::insert("INSERT INTO target SELECT * FROM source");
            let rows = (0..size)
                .map(|ordinal| policy::identity_row(i64::try_from(ordinal).unwrap(), true))
                .collect::<Vec<_>>();
            policy::should_select_insert_source_width();
            policy::should_report_the_first_wrong_source_width(&rows);
            policy::should_apply_declared_identity_overrides(&rows);
            counted(runner, case, start, invocations, size, || {
                let width = insert_source_width(black_box(&insert), &schema);
                validate_insert_source_rows(&rows, width).expect("valid batch widths");
                // Identity policy takes the rows by value. Construct an owned
                // copy for each invocation of the fixed input batch.
                let (_, retained) =
                    policy::apply_identity(Some(InsertOverriding::User), black_box(&rows).clone())
                        .expect("valid identity policy");
                Sample::new(rows.len(), black_box(retained).len())
            });
        }
    }
}

fn keyed_returning(runner: &mut CassieStressRunner) {
    let case = subsystem(
        "mutation_keyed_returning",
        "128-types",
        128,
        OperationUnit::Statement,
    );
    if runner.is_enabled(&case) {
        let start = Instant::now();
        let fields = payload::schema(128);
        let names = policy::returning_names(fields.len());
        let names = names.each_ref().map(String::as_str);
        let predicates = policy::fixture_predicates();
        policy::should_extract_ordered_non_null_equality_candidates(&predicates);
        policy::should_resolve_exact_and_qualified_returning_types(&fields, &names);
        counted(runner, case, start, 64, predicates.len(), || {
            let mut ready = 0;
            for predicate in black_box(&predicates) {
                black_box(policy::keyed_candidates(predicate));
                let types = black_box(policy::returning(&fields, &names));
                ready += usize::from(types.len() == names.len());
            }
            Sample::new(predicates.len(), ready)
        });
    }
}

fn array_updates(runner: &mut CassieStressRunner) {
    for (scale, width, invocations) in [("8-elements", 8_i32, 128), ("256-elements", 256_i32, 32)] {
        let case = subsystem(
            "mutation_array_update",
            scale,
            usize::try_from(width).unwrap(),
            OperationUnit::Operation,
        );
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let (stored, replacement) = assignments::stored_and_replacement(width);
            assignments::should_preserve_array_bounds_across_growth(width, &stored);
            counted(runner, case, start, invocations, 1, || {
                let output = assignments::apply_growth(width, black_box(&stored), &replacement);
                Sample::new(1, usize::from(!black_box(output).is_empty()))
            });
        }
    }
}

fn truncate_closures(runner: &mut CassieStressRunner) {
    for (scale, size, invocations) in [("8-relations", 8, 32), ("64-relations", 64, 16)] {
        let case = subsystem("mutation_truncate", scale, size, OperationUnit::Plan);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let fixture = references::TruncateFixture::new(size);
            fixture.should_close_the_truncation_graph_in_dependency_order();
            counted(runner, case, start, invocations, 2, || {
                let produced = black_box([false, true])
                    .into_iter()
                    .filter(|enabled| black_box(fixture.expand(*enabled)).is_ok())
                    .count();
                Sample::new(2, produced)
            });
        }
    }
}

fn reference_proofs(runner: &mut CassieStressRunner) {
    for (scale, size, invocations) in [("4-catalog-tables", 4, 32), ("12-catalog-tables", 12, 8)] {
        let case = subsystem("mutation_reference_proof", scale, size, OperationUnit::Plan);
        if runner.is_enabled(&case) {
            let start = Instant::now();
            let original = references::proof_catalog(size, false);
            let changed = references::proof_catalog(size, true);
            references::should_validate_reference_proof_against_catalog_changes(
                &original, &changed,
            );
            let controls = references::proof_controls();
            let witness = references::capture(&original, &controls).unwrap();
            let inputs = [(&original, true), (&changed, false)];
            counted(runner, case, start, invocations, 2, || {
                let mut verified = 0;
                for &(catalog, expected) in black_box(&inputs) {
                    let current = references::capture(catalog, &controls).unwrap();
                    verified +=
                        usize::from(black_box(witness.still_valid(&current, false)) == expected);
                }
                Sample {
                    operations: inputs.len(),
                    results: verified,
                    peak: controls.peak_query_memory_bytes(),
                }
            });
        }
    }
}
