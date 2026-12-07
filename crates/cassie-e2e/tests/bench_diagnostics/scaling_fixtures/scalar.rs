use std::path::PathBuf;

use cassie::types::Value;
use cassie_test_support::support_sql::new_in_memory_cassie;
use serde_json::json;

use super::workloads::{assert_explain_contains, BenchContext, SIMPLE_SCALING_SQL};

#[test]
fn should_use_the_point_lookup_path_given_an_independent_stored_id() {
    // Arrange
    let cassie = new_in_memory_cassie().expect("create an in-memory benchmark fixture");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("start the benchmark fixture");
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (id TEXT, title TEXT)",
            vec![],
        )
        .expect("declare the stored id field");
    for (identity, title) in [("doc-1", "title-1"), ("other-row", "other-title")] {
        context
            .cassie
            .midge
            .put_document(
                "bench_documents",
                Some(identity.to_owned()),
                json!({"id": "doc-1", "title": title}),
            )
            .expect("seed the stored fields and physical identity");
    }

    // Act
    let params = vec![Value::String("doc-1".to_owned())];
    let plan = assert_explain_contains(
        &context,
        SIMPLE_SCALING_SQL,
        params.clone(),
        "access_path=point_lookup",
    );
    let benchmark_row = context
        .cassie
        .execute_sql(&context.session, SIMPLE_SCALING_SQL, params)
        .expect("execute the registered bound query");
    let other_row = context
        .cassie
        .execute_sql(
            &context.session,
            SIMPLE_SCALING_SQL,
            vec![Value::String("other-row".to_owned())],
        )
        .expect("select the row whose physical identity differs from its stored id");

    // Assert
    assert_eq!(plan.selected_access_path, "point_lookup");
    assert_eq!(
        benchmark_row.rows(),
        [[
            Value::String("doc-1".to_owned()),
            Value::String("title-1".to_owned())
        ]]
    );
    assert_eq!(
        other_row.rows(),
        [[
            Value::String("doc-1".to_owned()),
            Value::String("other-title".to_owned())
        ]]
    );
}
