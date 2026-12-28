use super::{Basis, PlannedStatistics};
use cassie_core::catalog::storage_metadata::{CollectionCardinalityStats, FieldCardinalityStats};
use std::collections::HashMap;

fn row_count_only(row_count: u64, built_generation: u64) -> CollectionCardinalityStats {
    CollectionCardinalityStats {
        built_generation,
        row_count,
        hydrated: true,
        ..CollectionCardinalityStats::default()
    }
}

fn statistics(row_count: u64, built_generation: u64) -> CollectionCardinalityStats {
    let mut stats = row_count_only(row_count, built_generation);
    stats.set_field_stats("id".to_owned(), FieldCardinalityStats::default());
    stats
}

fn planned(basis: Option<&CollectionCardinalityStats>) -> PlannedStatistics {
    PlannedStatistics {
        collection: "events".to_owned(),
        basis: basis.and_then(Basis::of),
    }
}

fn holds(planned: &PlannedStatistics, current: Option<CollectionCardinalityStats>) -> bool {
    planned.hold_in(
        &current
            .map(|stats| ("events".to_owned(), stats))
            .into_iter()
            .collect::<HashMap<_, _>>(),
    )
}

#[test]
fn should_hold_until_a_table_changes_by_a_tenth_beyond_fifty_rows() {
    // Arrange
    let small = planned(Some(&statistics(0, 1)));
    let large = planned(Some(&statistics(1_000, 1)));

    // Act
    let held = [
        holds(&small, Some(statistics(50, 1))),
        holds(&small, Some(statistics(51, 1))),
        holds(&large, Some(statistics(1_150, 1))),
        holds(&large, Some(statistics(1_151, 1))),
        holds(&large, Some(statistics(850, 1))),
        holds(&large, Some(statistics(849, 1))),
    ];

    // Assert
    assert_eq!(held, [true, false, true, false, true, false]);
}

#[test]
fn should_not_hold_after_statistics_are_built_again() {
    // Arrange
    let planned = planned(Some(&statistics(1_000, 1)));

    // Act
    let held = holds(&planned, Some(statistics(1_000, 2)));

    // Assert
    assert!(!held);
}

#[test]
fn should_compare_generations_only_for_sampled_tables() {
    // Arrange
    let planned = planned(Some(&row_count_only(10, 1)));

    // Act
    let held = [
        holds(&planned, Some(row_count_only(10, 2))),
        holds(&planned, Some(statistics(10, 1))),
    ];

    // Assert
    assert_eq!(held, [true, false]);
}

#[test]
fn should_not_hold_once_statistics_appear_or_disappear() {
    // Arrange
    let known = planned(Some(&statistics(10, 1)));
    let unknown = planned(None);

    // Act
    let held = [
        holds(&known, None),
        holds(&unknown, Some(statistics(10, 1))),
        holds(&unknown, None),
    ];

    // Assert
    assert_eq!(held, [false, false, true]);
}

/// Refs #1871.
#[test]
fn should_track_the_derived_table_without_walking_the_filter_as_cte_input() {
    // Arrange
    let predicate = vec!["id > 0"; 128].join(" AND ");
    let sql = format!("SELECT COUNT(*) FROM (SELECT id FROM kept) t WHERE {predicate}");
    let parsed = cassie_sql::parse_statement(&sql).expect("parse");
    let cassie_sql::ast::QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT");
    };
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        cassie_runtime::controls::ExecutionSettings::default(),
        std::time::Instant::now(),
    );
    let stats = HashMap::from([("kept".to_owned(), row_count_only(1, 0))]);
    let mut dependencies = Vec::new();

    // Act
    let outcome = PlannedStatistics::track_nested_reads(
        &mut dependencies,
        &crate::SelectParts::of(&select),
        &stats,
        &controls,
    );

    // Assert
    assert!(outcome.is_ok());
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].collection, "kept");
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1871.
#[test]
fn should_admit_shallow_set_branches_without_reserving_the_maximum_scope_depth() {
    // Arrange
    let parsed = cassie_sql::parse_statement("SELECT 1 UNION ALL SELECT 2").expect("parse");
    let cassie_sql::ast::QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT");
    };
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        cassie_runtime::controls::ExecutionSettings {
            query_memory_budget_bytes: 512,
            ..Default::default()
        },
        std::time::Instant::now(),
    );
    let mut dependencies = Vec::new();

    // Act
    let outcome = PlannedStatistics::track_nested_reads(
        &mut dependencies,
        &crate::SelectParts::of(&select),
        &HashMap::new(),
        &controls,
    );

    // Assert
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(dependencies, [] as [PlannedStatistics; 0]);
    assert!(controls.peak_query_memory_bytes() <= 512);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
