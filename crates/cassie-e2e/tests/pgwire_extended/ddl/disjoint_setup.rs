//! A schema initializer submits its table and dependent index as a single Simple Query.

use crate::support_pgwire as wire;
use crate::support_type_metadata_contract::run_cycles;

#[test]
fn should_publish_an_indexed_table_from_one_simple_query() {
    // Arrange
    let ddl = "CREATE TABLE IF NOT EXISTS delivery_outcomes (projection_key TEXT, delivery_id TEXT, \
               campaign_id TEXT, PRIMARY KEY (projection_key, delivery_id)); \
               CREATE INDEX IF NOT EXISTS delivery_campaign ON \"delivery_outcomes\" (projection_key, campaign_id)";
    let inspect = "SELECT indexname FROM pg_catalog.pg_indexes WHERE schemaname = 'public' \
                   AND tablename = 'delivery_outcomes' AND indexname = 'delivery_campaign'";

    // Act
    let batches = run_cycles(
        "ddl_table_index_batch",
        &[],
        vec![
            vec![wire::simple_query_frame(ddl)],
            vec![wire::simple_query_frame(inspect)],
        ],
    );

    // Assert
    for batch in &batches {
        if let Some((_, payload)) = batch.iter().find(|(tag, _)| *tag == b'E') {
            panic!(
                "unexpected SQL error: {:?}",
                wire::parse_error_fields(payload)
            );
        }
        assert_eq!(batch.last(), Some(&(b'Z', vec![b'I'])));
    }
    let completions: Vec<_> = batches[0]
        .iter()
        .filter(|(tag, _)| *tag == b'C')
        .map(|(_, payload)| payload.as_slice())
        .collect();
    assert_eq!(
        completions,
        [b"CREATE TABLE\0".as_slice(), b"CREATE INDEX\0".as_slice()]
    );
    assert_eq!(
        wire::data_rows(&batches[1]),
        [vec![Some("delivery_campaign".to_owned())]]
    );
}

#[test]
fn should_discard_the_table_given_a_failing_index_in_one_simple_query() {
    // Arrange
    let ddl = "CREATE TABLE batch_index_failure (id INTEGER);                CREATE INDEX batch_missing_column ON batch_index_failure (missing)";
    let inspect = "SELECT table_name FROM information_schema.tables                    WHERE table_schema = 'public' AND table_name = 'batch_index_failure'";

    // Act
    let batches = run_cycles(
        "ddl_index_batch_rollback",
        &[],
        vec![
            vec![wire::simple_query_frame(ddl)],
            vec![wire::simple_query_frame(inspect)],
        ],
    );

    // Assert
    assert_eq!(wire::error_code(&batches[0]).as_deref(), Some("42703"));
    assert_eq!(
        batches[0].iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        [b'E', b'Z']
    );
    assert_eq!(batches[0].last(), Some(&(b'Z', vec![b'I'])));
    assert_eq!(wire::error_code(&batches[1]), None);
    assert_eq!(
        wire::data_rows(&batches[1]),
        Vec::<Vec<Option<String>>>::new()
    );
}
