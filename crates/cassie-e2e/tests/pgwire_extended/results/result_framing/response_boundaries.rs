use super::{binary_round_trip, configured_cassie, simple_round_trip, support};

/// Refs #1866
#[test]
fn should_deliver_exact_rows_when_a_response_or_one_frame_crosses_the_send_buffer() {
    // Arrange
    // The server's 8192-byte send buffer is smaller than this single row, and
    // smaller than the second response even though each of its rows fits.
    let cases = [
        (
            "SELECT repeat('ab', 4096) || 'é' AS payload",
            vec!["ab".repeat(4096) + "é"],
        ),
        (
            "SELECT CASE id WHEN 1 THEN repeat('ab', 2048) || 'a'
                            WHEN 2 THEN repeat('cd', 2048) || 'b'
                            ELSE 'tail' END AS payload
             FROM (VALUES (1), (2), (3)) AS pieces(id) ORDER BY id",
            vec![
                "ab".repeat(2048) + "a",
                "cd".repeat(2048) + "b",
                "tail".to_owned(),
            ],
        ),
    ];

    for (sql, expected) in cases {
        // Act
        let (cassie, path) = configured_cassie("wide-simple-response", &[]);
        let simple = simple_round_trip(cassie, path, sql);
        let (cassie, path) = configured_cassie("wide-binary-response", &[]);
        let binary = binary_round_trip(cassie, path, sql);

        // Assert: binary TEXT carries the same payload octets as text TEXT.
        let rows: Vec<_> = expected
            .iter()
            .map(|value| vec![Some(value.clone())])
            .collect();
        let command = format!("SELECT {}\0", rows.len());
        for (format, frames) in [(0, simple), (1, binary)] {
            assert_eq!(support::error_code(&frames), None);
            assert_eq!(support::data_rows(&frames), rows);
            let material = frames
                .iter()
                .filter(|(tag, _)| matches!(*tag, b'T' | b'D' | b'C' | b'Z'))
                .map(|(tag, _)| *tag)
                .collect::<Vec<_>>();
            let mut tags = vec![b'T'];
            tags.extend(std::iter::repeat_n(b'D', rows.len()));
            tags.extend_from_slice(b"CZ");
            assert_eq!(material, tags);
            let (_, description) = frames
                .iter()
                .find(|(tag, _)| *tag == b'T')
                .expect("descriptor");
            let fields = support::parse_row_description(description);
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].name, "payload");
            assert_eq!(fields[0].type_oid, 25);
            assert_eq!(fields[0].format_code, format);
            assert_eq!(frames[frames.len() - 2].1, command.as_bytes());
            assert_eq!(
                frames.last().map(|(_, body)| body.as_slice()),
                Some(&b"I"[..])
            );
        }
    }
}
