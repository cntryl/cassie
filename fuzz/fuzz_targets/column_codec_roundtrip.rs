#![no_main]

use cassie_storage::column_batch_format_v1::{
    decode_column_chunk, encode_column_chunk, LogicalType,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() {
        return;
    }
    let logical_type = match data[0] % 5 {
        0 => LogicalType::Int64,
        1 => LogicalType::Float64,
        2 => LogicalType::Boolean,
        3 => LogicalType::Utf8,
        _ => LogicalType::Complex,
    };
    let values = data[1..]
        .chunks(8)
        .take(4_096)
        .map(|bytes| value_for(logical_type, bytes))
        .collect::<Vec<_>>();
    let encoded =
        encode_column_chunk(logical_type, &values).expect("generated scalar fixture should encode");
    let decoded =
        decode_column_chunk(&encoded.bytes).expect("encoded scalar fixture should decode");
    assert_eq!(decoded.values, values);
});

fn value_for(logical_type: LogicalType, bytes: &[u8]) -> serde_json::Value {
    if bytes.first().is_some_and(|byte| byte % 11 == 0) {
        return serde_json::Value::Null;
    }
    let mut padded = [0_u8; 8];
    padded[..bytes.len()].copy_from_slice(bytes);
    match logical_type {
        LogicalType::Int64 => serde_json::json!(i64::from_le_bytes(padded)),
        LogicalType::Float64 => {
            let value = f64::from_bits(u64::from_le_bytes(padded));
            serde_json::Number::from_f64(if value.is_finite() { value } else { 0.0 })
                .map_or(serde_json::Value::Null, serde_json::Value::Number)
        }
        LogicalType::Boolean => serde_json::Value::Bool(padded[0] & 1 == 1),
        LogicalType::Utf8 => serde_json::Value::String(
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        ),
        LogicalType::Complex => serde_json::json!({ "bytes": bytes }),
    }
}
