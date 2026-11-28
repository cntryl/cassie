//! Parse must resolve unqualified INSERT targets in the connection's active schema.

use super::support_parameter_occurrence_wire::{run_script, Step};
use super::support_pgwire as wire;

#[test]
fn should_infer_nullable_upsert_parameter_from_the_search_path_target() {
    // Arrange
    let setup = [
        "CREATE SCHEMA run_schema",
        "SET search_path TO run_schema",
        "CREATE TABLE checkpoints (tenant TEXT, id TEXT, ticks BIGINT, PRIMARY KEY (tenant, id))",
        "INSERT INTO checkpoints (tenant, id, ticks) VALUES ('a', 'b', 7)",
    ];
    let mut steps: Vec<_> = setup
        .iter()
        .map(|sql| Step::ThroughReady(vec![wire::simple_query_frame(sql)]))
        .collect();
    let sql = "INSERT INTO checkpoints (tenant, id, ticks) VALUES ($1, $2, $3) \
               ON CONFLICT (tenant, id) DO UPDATE SET ticks = EXCLUDED.ticks";
    steps.push(Step::ThroughReady(vec![
        wire::parse_frame_with_types("", sql, &[25, 25, 0]),
        wire::describe_statement_frame(""),
        wire::bind_frame_with_formats("", "", &[0], &[Some(b"a"), Some(b"b"), None], &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]));
    steps.push(Step::ThroughReady(vec![wire::simple_query_frame(
        "SELECT ticks FROM run_schema.checkpoints WHERE tenant = 'a' AND id = 'b'",
    )]));

    // Act
    let responses = run_script("upsert-null-in-search-path", steps);

    // Assert
    for frames in &responses {
        if let Some((_, error)) = frames.iter().find(|(tag, _)| *tag == b'E') {
            panic!(
                "unexpected pgwire error: {:?}",
                wire::parse_error_fields(error)
            );
        }
    }
    let description = responses[setup.len()]
        .iter()
        .find(|(tag, _)| *tag == b't')
        .expect("prepared upsert describes its inputs");
    assert_eq!(
        wire::parse_parameter_description(&description.1),
        [25, 25, 20]
    );
    assert_eq!(wire::data_rows(&responses[setup.len() + 1]), [vec![None]]);
}
