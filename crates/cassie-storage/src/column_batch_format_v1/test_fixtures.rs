//! Test-only encoded column-batch fixtures.

use super::{encode_plain_column_chunk, Codec, LogicalType};

/// Builds a valid non-Plain Boolean chunk for source fallback tests.
#[must_use]
#[doc(hidden)]
pub fn nonplain_boolean_chunk_for_test(codec: Codec) -> Vec<u8> {
    let mut bytes = encode_plain_column_chunk(
        LogicalType::Boolean,
        &[
            serde_json::json!(false),
            serde_json::json!(true),
            serde_json::json!(false),
        ],
    )
    .expect("framing")
    .bytes;
    let mut payload = Vec::new();
    match codec {
        Codec::Constant => payload.push(1),
        Codec::Rle => {
            payload.extend_from_slice(&3_u32.to_le_bytes());
            for value in [0, 1, 0] {
                payload.extend_from_slice(&1_u32.to_le_bytes());
                payload.extend_from_slice(&1_u32.to_le_bytes());
                payload.push(value);
            }
        }
        Codec::Dictionary => {
            payload.extend_from_slice(&2_u32.to_le_bytes());
            for value in [0, 1] {
                payload.extend_from_slice(&1_u32.to_le_bytes());
                payload.push(value);
            }
            payload.extend_from_slice(&1_u32.to_le_bytes()); // one index block
            payload.push(3);
            payload.extend_from_slice(&0_u64.to_le_bytes());
            payload.push(1);
            payload.extend_from_slice(&1_u32.to_le_bytes());
            payload.push(0b0000_0010);
        }
        _ => panic!("non-Plain fixture"),
    }
    bytes[7] = codec as u8;
    bytes[22..26].copy_from_slice(
        &u32::try_from(payload.len())
            .expect("small payload")
            .to_le_bytes(),
    );
    bytes.truncate(35);
    bytes.extend(payload);
    bytes
}
