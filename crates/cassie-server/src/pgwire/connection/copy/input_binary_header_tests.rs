use super::input::parse_binary_payload_with_columns;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

fn message(payload: &[u8]) -> (String, String) {
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let Err(error) = parse_binary_payload_with_columns(payload, &[], &controls) else {
        panic!("payload must be rejected");
    };
    match error {
        super::filter::CopyWhereError::Cassie(error) => {
            let descriptor = error.descriptor();
            (descriptor.sql_state.to_owned(), descriptor.message)
        }
        _ => panic!("unexpected COPY error variant"),
    }
}

#[test]
fn should_report_unrecognized_signature_for_a_payload_shorter_than_the_signature() {
    // Arrange
    let payload = b"x";

    // Act
    let result = message(payload);

    // Assert
    assert_eq!(
        result,
        (
            "22P04".to_owned(),
            "COPY file signature not recognized".to_owned()
        )
    );
}
