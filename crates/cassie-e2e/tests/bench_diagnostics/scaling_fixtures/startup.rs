use std::path::Path;
use std::time::Instant;

use cassie::app::Cassie;
use cassie::catalog::CollectionCardinalityStats;
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

use super::workloads::{
    benchmark_data_dir, prepare_startup_context, publish_startup_cardinality, BenchContext,
    StartupFixture, ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
};
use crate::fixture_dir;

fn start_local(path: &Path) -> BenchContext {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES;
    let cassie =
        Cassie::new_local_with_data_dir_and_config(path, config).expect("local startup store");
    BenchContext::start(cassie, path.to_path_buf()).expect("start local benchmark context")
}

fn raw_stats(context: &BenchContext, name: &str) -> CollectionCardinalityStats {
    context
        .cassie
        .midge
        .list_cardinality_stats()
        .expect("list fixture stats")
        .remove(name)
        .expect("persisted fixture stats")
}

#[test]
fn should_reopen_startup_cardinality_from_distinct_native_keys() {
    // Arrange
    let path = benchmark_data_dir("startup-distinct-native-keys");
    let _directory = fixture_dir::FixtureDir::new(path.clone());
    let context = start_local(&path);
    prepare_startup_context(&context, 2).expect("seed the actual startup fixture");
    let cassie = &context.cassie;
    let name = cassie.midge.canonical_collection_name(&context.collection);
    let durable = cassie.midge.collection_metadata(&name).unwrap().unwrap();
    let physical = cassie
        .midge
        .row_schema(&name)
        .expect("physical fixture schema");
    let original = cassie
        .catalog
        .get_collection(&name)
        .expect("catalog identity");
    let old = raw_stats(&context, &name);
    let mut rewritten = cassie
        .midge
        .get_document(&name, "doc-0")
        .unwrap()
        .unwrap()
        .payload;
    rewritten["title"] = serde_json::json!("overwritten");
    cassie
        .midge
        .put_document(&name, Some("doc-0".to_owned()), rewritten)
        .expect("replace one native key");
    let generation = cassie.midge.collection_generation(&name).unwrap();
    let stale = cassie.midge.get_cardinality_stats(&name).unwrap();
    let controls = QueryExecutionControls::from_limits(&cassie.runtime().limits(), Instant::now());

    // Act
    publish_startup_cardinality(&context, 2, &controls)
        .expect("verify and publish actual cardinality");
    let persisted = cassie.midge.get_cardinality_stats(&name).unwrap().unwrap();
    cassie.shutdown();
    drop(context);
    let reopened = start_local(&path);
    let reopened_meta = reopened.cassie.catalog.get_collection(&name).unwrap();
    let reopened_stats = reopened
        .cassie
        .catalog
        .get_cardinality_stats(&name)
        .unwrap();

    // Assert
    assert!(durable.storage_id > 0);
    assert_eq!(original.storage_id, durable.storage_id);
    assert_eq!(physical.relation_id, durable.storage_id);
    assert!(old.hydrated, "the small fixture's index DDL builds a hint");
    assert!(generation > old.built_generation);
    assert!(stale.is_none());
    assert_eq!(
        persisted,
        CollectionCardinalityStats {
            built_generation: generation,
            row_count_carry: 0,
            row_count: 2,
            hydrated: true,
            indexes: std::collections::BTreeMap::new(),
            fields: std::collections::BTreeMap::new(),
        }
    );
    assert_eq!(reopened_meta.storage_id, durable.storage_id);
    assert_eq!(reopened_stats, persisted);
    assert!(reopened
        .cassie
        .catalog
        .get_index(&name, "bench_documents_status_score_idx")
        .is_some());
    assert_eq!(
        reopened
            .cassie
            .midge
            .get_document(&name, "doc-0")
            .unwrap()
            .unwrap()
            .payload["title"],
        "overwritten"
    );
    assert!(reopened
        .cassie
        .midge
        .get_document(&name, "doc-1")
        .unwrap()
        .is_some());
    reopened.cassie.shutdown();
}

/// Refs #2008.
#[test]
fn should_reopen_a_lifecycle_fixture_after_its_row_count_becomes_stale() {
    // Arrange
    let path = benchmark_data_dir("lifecycle-stale-cardinality");
    let _directory = fixture_dir::FixtureDir::new(path.clone());
    let context = start_local(&path);
    prepare_startup_context(&context, 2).expect("seed lifecycle documents");
    let midge = &context.cassie.midge;
    let name = midge.canonical_collection_name(&context.collection);
    let document = midge.get_document(&name, "doc-0").unwrap().unwrap();
    midge
        .put_document(&name, Some("doc-0".to_owned()), document.payload)
        .expect("advance the native generation");
    assert!(midge.get_cardinality_stats(&name).unwrap().is_none());

    // Act
    let fixture = StartupFixture::from_context(context, 2).expect("publish lifecycle count");
    let reopened = start_local(&path);

    // Assert
    let stats = reopened
        .cassie
        .catalog
        .get_cardinality_stats(&name)
        .unwrap();
    assert!(stats.hydrated);
    assert_eq!(stats.row_count, 2);
    assert_eq!(
        stats.built_generation,
        reopened.cassie.midge.collection_generation(&name).unwrap()
    );
    assert!(
        stats.fields.is_empty(),
        "the published count should avoid a rebuild"
    );
    reopened.cassie.shutdown();
    drop(reopened);
    fixture.cleanup().unwrap();
}

#[test]
fn should_preserve_startup_stats_when_the_native_count_is_refused() {
    // Arrange
    let path = benchmark_data_dir("startup-refused-cardinality");
    let _directory = fixture_dir::FixtureDir::new(path.clone());
    let context = start_local(&path);
    prepare_startup_context(&context, 2).expect("seed the actual startup fixture");
    let cassie = &context.cassie;
    let name = cassie.midge.canonical_collection_name(&context.collection);
    let old = raw_stats(&context, &name);
    let catalog_before = cassie.catalog.get_cardinality_stats(&name);
    let mut limits = cassie.runtime().limits();
    limits.query_memory_budget_bytes = 1;
    let controls = QueryExecutionControls::from_limits(&limits, Instant::now());

    // Act
    let refusal = publish_startup_cardinality(&context, 2, &controls);

    // Assert
    assert!(matches!(refusal, Err(CassieError::ResourceLimit(_))));
    assert_eq!(raw_stats(&context, &name), old);
    assert_eq!(cassie.catalog.get_cardinality_stats(&name), catalog_before);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    cassie.shutdown();
}

#[test]
fn should_preserve_startup_stats_given_an_incorrect_fixture_count() {
    // Arrange
    let path = benchmark_data_dir("startup-wrong-cardinality");
    let _directory = fixture_dir::FixtureDir::new(path.clone());
    let context = start_local(&path);
    prepare_startup_context(&context, 2).expect("seed the actual startup fixture");
    let cassie = &context.cassie;
    let name = cassie.midge.canonical_collection_name(&context.collection);
    let old = raw_stats(&context, &name);
    let checked_before = cassie.midge.get_cardinality_stats(&name).unwrap();
    let controls = QueryExecutionControls::from_limits(&cassie.runtime().limits(), Instant::now());

    // Act
    let mismatch = publish_startup_cardinality(&context, 3, &controls);

    // Assert
    assert!(matches!(mismatch, Err(CassieError::Execution(_))));
    assert_eq!(raw_stats(&context, &name), old);
    assert_eq!(
        cassie.midge.get_cardinality_stats(&name).unwrap(),
        checked_before
    );
    cassie.shutdown();
}
