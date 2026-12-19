use super::Catalog;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::time::Instant;

#[test]
fn should_interrupt_the_controlled_index_namespace_lookup() {
    // Arrange
    let catalog = Catalog::new();
    catalog.register_collection("postgres.public.rows", Vec::new());
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let result = catalog.index_relation_name_occupied(
        "postgres.public.idx",
        "postgres",
        false,
        Some(&controls),
    );

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_controlled_namespace_name_owners_when_admission_fails() {
    // Arrange
    let catalog = Catalog::new();
    catalog.register_collection("postgres.public.rows", Vec::new());
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: 1,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());

    // Act
    let result = catalog.index_relation_name_occupied(
        "postgres.public.idx",
        "postgres",
        false,
        Some(&controls),
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_names_when_cancelled_during_collection_snapshot() {
    // Arrange
    let catalog = Catalog::new();
    catalog.register_collection("postgres.public.rows", Vec::new());
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );

    // Act
    let result = catalog.index_relation_name_occupied_with(
        "postgres.public.idx",
        "postgres",
        false,
        Some(&controls),
        || cancellation.cancel(),
        || {},
    );

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_interrupt_while_waiting_for_a_catalog_guard() {
    // Arrange
    let catalog = Catalog::new();
    let held = catalog.state.collections().write();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let worker_catalog = catalog.clone();
    let worker_controls = controls.clone();
    let (started, received) = std::sync::mpsc::channel();
    let (finished, completion) = std::sync::mpsc::channel();

    // Act
    let worker = std::thread::spawn(move || {
        let mut started = Some(started);
        let result = worker_catalog.index_relation_name_occupied_with(
            "postgres.public.idx",
            "postgres",
            false,
            Some(&worker_controls),
            || {},
            || {
                if let Some(started) = started.take() {
                    started.send(()).expect("signal blocked worker");
                }
            },
        );
        finished.send(result).expect("report worker result");
    });
    received
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("worker waited for guard");
    cancellation.cancel();
    let result = completion.recv_timeout(std::time::Duration::from_secs(5));
    drop(held);
    worker.join().expect("worker stopped");

    // Assert
    assert!(matches!(
        result.expect("cancelled while guard held"),
        Err(CassieError::QueryCanceled)
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_an_acquired_guard_when_cancelled_at_the_acquisition_boundary() {
    // Arrange
    let map = cassie_catalog::state::CatalogMap::<()>::new();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );

    // Act
    let result = super::read_catalog_map(&map, Some(&controls), &mut || {}, &mut || {
        cancellation.cancel();
    });

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert!(map.try_write().is_some());
}

#[test]
fn should_fail_closed_for_two_materialized_owners_of_one_output() {
    // Arrange
    let catalog = Catalog::new();
    catalog.register_collection("postgres.public.physical", Vec::new());
    for name in ["postgres.public.first", "postgres.public.second"] {
        let mut projection = crate::catalog::ProjectionMeta::new(name, 1);
        projection.kind = crate::catalog::ProjectionKind::Materialized;
        projection
            .versions
            .push(crate::catalog::ProjectionVersionMeta {
                version_id: "v1".to_owned(),
                output_collection: "postgres.public.physical".to_owned(),
                definition_fingerprint: 0,
                source_schema_epoch: 0,
                state: crate::catalog::ProjectionVersionState::Active,
                created_ms: 0,
                activated_ms: None,
                retired_ms: None,
                last_error: None,
                verification: crate::catalog::ProjectionRebuildVerificationMeta::default(),
                source_generations: None,
            });
        catalog.register_projection_metadata(projection);
    }
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());

    // Act
    let result = catalog.index_relation_name_occupied(
        "postgres.public.idx",
        "postgres",
        false,
        Some(&controls),
    );

    // Assert
    assert!(result.is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_read_canonical_index_namespace_components_without_query_scratch() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 1,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );

    // Act
    let parts = super::Parts::parse("postgres.run_19.checkpoints_by_id", Some(&controls))
        .expect("parts can borrow the already captured catalog name");

    // Assert
    assert_eq!(
        parts.components("default_db"),
        ("postgres", "run_19", "checkpoints_by_id")
    );
    assert_eq!(controls.peak_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_identifier_semantics_for_namespace_names_outside_the_fast_path() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let names = [
        (
            r#"db."My.Schema"."quoted""Name""#,
            Some(("db", "My.Schema", "quoted\"Name")),
        ),
        (
            "Db.Schema.CHECKPOINTS",
            Some(("db", "schema", "checkpoints")),
        ),
        ("db..bad", None),
        ("db.schema.table.extra", None),
    ];

    // Act
    let parsed = names.map(|(name, _)| super::Parts::parse(name, Some(&controls)));

    // Assert
    for ((_, expected), result) in names.iter().zip(&parsed) {
        assert_eq!(
            result
                .as_ref()
                .ok()
                .map(|parts| parts.components("default_db")),
            *expected
        );
    }
}

thread_local! {
    static ORDINARY_PROJECTION_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn observe_projection(projection: &crate::catalog::ProjectionMeta) {
    if projection.kind == crate::catalog::ProjectionKind::Collection {
        ORDINARY_PROJECTION_VISITS.set(ORDINARY_PROJECTION_VISITS.get() + 1);
    }
}

#[test]
fn should_visit_each_ordinary_projection_once_during_an_index_namespace_check() {
    // Arrange
    let catalog = Catalog::new();
    for name in [
        "postgres.run_a.docs",
        "postgres.run_b.docs",
        "postgres.run_c.docs",
    ] {
        catalog.register_collection(name, vec![]);
    }
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    ORDINARY_PROJECTION_VISITS.set(0);

    // Act
    let occupied = catalog
        .index_relation_name_occupied("postgres.run_b.docs", "postgres", false, Some(&controls))
        .expect("valid table names");

    // Assert
    assert!(occupied);
    assert_eq!(ORDINARY_PROJECTION_VISITS.get(), 3);
}
