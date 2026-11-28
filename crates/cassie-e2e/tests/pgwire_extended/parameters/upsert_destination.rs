//! An unqualified upsert must infer its parameters from the effective `search_path`.

use super::support_parameter_occurrence_wire::{run_script, Step};
use super::support_pgwire as wire;

fn simple(sql: &str) -> Step {
    Step::ThroughReady(vec![wire::simple_query_frame(sql)])
}

#[test]
fn should_infer_nullable_upsert_parameter_from_the_search_path_target() {
    // Arrange
    let targets = [("run_a", "opened_ticks"), ("run_b", "finished_ticks")];
    let mut setup = Vec::new();
    for (schema, ticks) in targets {
        for sql in [
            format!("CREATE SCHEMA {schema}"),
            format!("SET search_path TO {schema}"),
            format!("CREATE TABLE checkpoints (tenant TEXT, id TEXT, {ticks} BIGINT, PRIMARY KEY (tenant, id))"),
            format!("INSERT INTO checkpoints (tenant, id, {ticks}) VALUES ('a', 'b', 7)"),
        ] {
            setup.push(simple(&sql));
        }
    }
    let setup_count = setup.len();
    // Exercise both targets in the same catalog. A lookup that picks the first
    // table named checkpoints cannot resolve both nullable columns correctly.
    for (schema, ticks) in targets {
        setup.push(simple(&format!("SET search_path TO {schema}")));
        let upsert = format!(
            "INSERT INTO checkpoints (tenant, id, {ticks}) VALUES ($1, $2, $3) \
                             ON CONFLICT (tenant, id) DO UPDATE SET {ticks} = EXCLUDED.{ticks}"
        );
        setup.push(Step::ThroughReady(vec![
            wire::parse_frame_with_types("", &upsert, &[25, 25, 0]),
            wire::describe_statement_frame(""),
            wire::bind_frame_with_formats("", "", &[0], &[Some(b"a"), Some(b"b"), None], &[]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ]));
        setup.push(simple(&format!(
            "SELECT {ticks} FROM {schema}.checkpoints WHERE tenant = 'a' AND id = 'b'"
        )));
    }

    // Act
    let responses = run_script("upsert-null-in-search-path", setup);

    // Assert
    for frames in &responses {
        if let Some((_, error)) = frames.iter().find(|(tag, _)| *tag == b'E') {
            panic!(
                "unexpected pgwire error: {:?}",
                wire::parse_error_fields(error)
            );
        }
    }
    for cycle in responses[setup_count..].as_chunks::<3>().0 {
        let description = cycle[1]
            .iter()
            .find(|(tag, _)| *tag == b't')
            .expect("prepared upsert describes its inputs");
        assert_eq!(
            wire::parse_parameter_description(&description.1),
            [25, 25, 20]
        );
        assert_eq!(wire::data_rows(&cycle[2]), [vec![None]]);
    }
}
