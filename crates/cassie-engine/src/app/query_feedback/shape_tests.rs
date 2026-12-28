use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::runtime::{normalized_feedback_key, predicate_shape_computations};
use cassie_planner::physical::Operator;

/// Refs #1856.
#[test]
fn should_normalize_the_feedback_predicate_once_for_all_statement_keys() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("open memory");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE shape_items (id BIGINT, amount BIGINT)",
        "CREATE TABLE shape_owners (id BIGINT)",
        "CREATE INDEX shape_items_id ON shape_items (id)",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("create feedback fixture");
    }
    let sql = "SELECT sum(i.amount) FROM shape_items i JOIN shape_owners o ON i.id = o.id \
               WHERE i.id > 10";
    let parsed = cassie
        .parse_statement_for_session(Some(&session), sql)
        .expect("parse feedback lookup");
    let mut plan = cassie
        .compile_physical_plan(parsed, Some(&session), None)
        .expect("compile feedback plan");
    assert!(plan.operators.contains(&Operator::Join));
    assert!(plan.operators.contains(&Operator::Aggregate));
    // Explicitly exercise the index identity on the leading key. The planner is
    // free to choose any access path on these empty fixture tables.
    let table = cassie.midge.canonical_collection_name("shape_items");
    let index = cassie
        .catalog
        .get_index(&table, "shape_items_id")
        .expect("fixture index on the read collection");
    let plan = std::sync::Arc::make_mut(&mut plan);
    plan.collection.clone_from(&index.collection);
    plan.read.selected_index = Some(index.name.clone());
    let database = session.current_database();
    let search_path = session.cached_search_path();
    let schema_epoch = cassie.runtime.schema_epoch();
    let expected = [
        ("index_read", Some(&index)),
        ("join", None),
        ("aggregate", None),
    ]
    .map(|(family, selected)| {
        normalized_feedback_key(
            database.map(str::to_owned),
            search_path.clone(),
            schema_epoch,
            &plan.collection,
            family,
            &plan.logical,
            selected,
        )
    });
    let before = predicate_shape_computations();

    // Act
    let keys = cassie.feedback_keys_for_plan(database, &search_path, plan);
    let computed = predicate_shape_computations() - before;

    // Assert
    assert_eq!(keys, expected);
    assert_eq!(computed, 1, "all three keys describe one statement shape");
}
