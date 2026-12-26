//! Special `DOUBLE PRECISION` values read in the binary format.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::with_wire_fixture;

/// The number of a data row with one binary `float8` column.
fn number(payload: &[u8]) -> f64 {
    let bytes = payload[6..].try_into().expect("eight bytes");
    f64::from_be_bytes(bytes)
}

/// Refs #2609.
#[test]
fn should_send_special_double_precision_values_in_the_binary_format() {
    // Arrange
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE f (i INT PRIMARY KEY, x DOUBLE PRECISION)")
            .await;
        session
            .rows("INSERT INTO f VALUES (1, 'NaN'), (2, 'Infinity'), (3, '-Infinity')")
            .await;

        // Act
        let frames = session
            .exchange(vec![
                wire::parse_frame("", "SELECT x FROM f ORDER BY i"),
                wire::bind_frame_with_formats("", "", &[], &[], &[1]),
                wire::execute_frame(""),
                wire::sync_frame(),
            ])
            .await;

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        let values = frames
            .iter()
            .filter(|(tag, _)| *tag == b'D')
            .map(|(_, payload)| number(payload).to_bits())
            .collect::<Vec<_>>();
        assert_eq!(values.len(), 3);
        assert!(f64::from_bits(values[0]).is_nan());
        assert_eq!(
            values[1..],
            [f64::INFINITY.to_bits(), f64::NEG_INFINITY.to_bits()]
        );
    });
}
