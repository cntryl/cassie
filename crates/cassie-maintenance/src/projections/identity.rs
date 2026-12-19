//! Deterministic identities for materialized projection rows and definitions.

/// Derives a stable row id from a row's output index and JSON payload.
#[must_use]
pub fn deterministic_row_id(index: usize, payload: &serde_json::Value) -> String {
    format!("{:016x}-{index:016x}", fnv1a64(&payload.to_string()))
}

/// Fingerprints a projection definition's query text, ignoring ASCII case.
#[must_use]
pub fn definition_fingerprint(query: &str) -> u64 {
    fnv1a64(&format!(
        "definition-semantics-v1:{}",
        query.to_ascii_lowercase()
    ))
}

fn fnv1a64(input: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
