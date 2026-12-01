//! Exact `RowDescription` assertions shared by the output-source seam tests.

use super::support_pgwire as wire;
use super::support_type_metadata_contract as fixture;

pub fn assert_columns(
    frames: &fixture::Frames,
    expected: &[(&str, i32, i16, i32)],
    format: i16,
    descriptors: usize,
) {
    let descriptions = frames
        .iter()
        .filter(|(tag, _)| *tag == b'T')
        .map(|(_, payload)| wire::parse_row_description(payload))
        .collect::<Vec<_>>();
    assert_eq!(
        descriptions.len(),
        descriptors,
        "RowDescription frames must equal the Describe frames the cycle sent"
    );
    for (index, actual) in descriptions.into_iter().enumerate() {
        assert_eq!(actual.len(), expected.len());
        for (actual, (name, oid, size, modifier)) in actual.iter().zip(expected) {
            assert_eq!(
                (
                    actual.name.as_str(),
                    actual.type_oid,
                    actual.type_size,
                    actual.type_mod
                ),
                (*name, *oid, *size, *modifier)
            );
            assert_eq!(
                actual.format_code,
                if descriptors == 2 && index == 0 {
                    0
                } else {
                    format
                }
            );
        }
    }
}
