//! Prepared-DML Bind error precedence after the target relation is dropped.
//!
//! A one-byte binary BIGINT is malformed. Bind decodes the parameters before it
//! revalidates the statement, so the malformed value is reported first with or
//! without a result format, as PostgreSQL does (#1965). A well-formed value
//! still reaches the dropped relation.
use super::*;

async fn bind_after_drop(
    table: &str,
    parameter: Vec<u8>,
    result_formats: &[i16],
) -> Vec<(u8, Vec<u8>)> {
    let (harness, mut client) = WireHarness::bind(2).await;
    harness
        .cassie
        .execute_sql(
            &harness.session,
            &format!("CREATE TABLE {table} (v BIGINT)"),
            Vec::new(),
        )
        .expect("create target");
    send_parameter_parse(
        &mut client,
        format!("INSERT INTO {table} (v) VALUES ($1)").as_bytes(),
        &[20],
    )
    .await;
    send_statement_describe(&mut client).await;
    client.send(b'S', &[]).await;
    let described = client.through_ready().await;
    assert!(
        described.iter().all(|(tag, _)| *tag != b'E'),
        "Describe unexpectedly failed: {described:?}"
    );
    harness
        .cassie
        .execute_sql(&harness.session, &format!("DROP TABLE {table}"), Vec::new())
        .expect("drop target");
    send_bind(&mut client, &[1], &[Some(parameter)], result_formats).await;
    client.send(b'S', &[]).await;
    let frames = client.through_ready().await;
    harness.stop().await;
    frames
}

fn sqlstate(frames: &[(u8, Vec<u8>)]) -> Option<Vec<u8>> {
    frames
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .and_then(|(_, body)| {
            body.split(|byte| *byte == 0)
                .find_map(|field| field.strip_prefix(b"C").map(<[u8]>::to_vec))
        })
}

const MALFORMED: [u8; 1] = [7];
const WELL_FORMED: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 7];

#[test]
fn should_report_a_malformed_parameter_before_the_dropped_relation_with_a_result_format() {
    run_test(async {
        // Arrange
        let table = "pgwire_dml_precedence_with_format";

        // Act
        let frames = bind_after_drop(table, MALFORMED.to_vec(), &[0]).await;

        // Assert
        assert!(frames.iter().all(|(tag, _)| *tag != b'2'), "{frames:?}");
        assert_eq!(sqlstate(&frames), Some(b"08P01".to_vec()), "{frames:?}");
    });
}

#[test]
fn should_report_a_malformed_parameter_before_the_dropped_relation_without_a_result_format() {
    run_test(async {
        // Arrange
        let table = "pgwire_dml_precedence_without_format";

        // Act
        let frames = bind_after_drop(table, MALFORMED.to_vec(), &[]).await;

        // Assert
        assert!(frames.iter().all(|(tag, _)| *tag != b'2'), "{frames:?}");
        assert_eq!(sqlstate(&frames), Some(b"08P01".to_vec()), "{frames:?}");
    });
}

#[test]
fn should_report_the_dropped_relation_for_a_well_formed_parameter() {
    run_test(async {
        // Arrange
        let table = "pgwire_dml_precedence_well_formed";

        // Act
        let frames = bind_after_drop(table, WELL_FORMED.to_vec(), &[0]).await;

        // Assert
        assert!(frames.iter().all(|(tag, _)| *tag != b'2'), "{frames:?}");
        assert_eq!(sqlstate(&frames), Some(b"42P01".to_vec()), "{frames:?}");
    });
}
