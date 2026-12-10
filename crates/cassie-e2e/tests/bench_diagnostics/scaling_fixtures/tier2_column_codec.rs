//! The registered Tier 2 codec setup through its real engine benchmark fixture.

#[path = "../../../../cassie-engine/benches/support/context.rs"]
mod context;
#[path = "../../../../cassie-engine/benches/support/column_codec_context.rs"]
mod fixture;

use cassie_engine::types::Value;

#[test]
fn should_prepare_the_paired_compressible_codec_collection() {
    // Arrange
    // One full segment is sufficient to exercise the setup's real codec checks.
    let fixture_rows = 256;

    // Act
    let context = fixture::column_codec_acceptance_context(fixture_rows)
        .into_inner()
        .expect("prepare the registered Tier 2 codec fixture");
    let execute = |sql| {
        let plan = context
            .cassie
            .compile_sql_physical_plan_for_diagnostics(sql)
            .expect("compile the registered projection");
        context
            .cassie
            .execute_physical_plan_for_diagnostics(&context.session, &plan)
            .expect("run the registered projection")
    };
    let automatic = execute(fixture::COMPRESSIBLE_AUTO_SQL);
    let plain = execute(fixture::COMPRESSIBLE_PLAIN_SQL);

    // Assert
    let automatic = row_pairs(automatic.rows());
    let plain = row_pairs(plain.rows());
    assert_eq!(automatic.len(), 10);
    assert_eq!(automatic, plain);
    assert!(automatic
        .iter()
        .all(|(title, body)| title.starts_with("title-") && body.len() == 4_096));
}

fn row_pairs(rows: &[Vec<Value>]) -> Vec<(&str, &str)> {
    let mut pairs = rows
        .iter()
        .map(|row| {
            let [Value::String(title), Value::String(body)] = row.as_slice() else {
                panic!("the Tier 2 projection must return title and body as text");
            };
            (title.as_str(), body.as_str())
        })
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    pairs
}
