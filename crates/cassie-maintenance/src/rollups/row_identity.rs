//! Stable row identities for rollup output rows.

use cassie_catalog::catalog::RollupMeta;

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Derives the stable output row id from a rollup's bucket and group keys.
///
/// # Errors
///
/// Returns a message when the payload lacks the bucket or a group key, or when
/// the encoded identity cannot be serialized or sized.
pub fn stable_row_id(meta: &RollupMeta, payload: &serde_json::Value) -> Result<String, String> {
    let mut identity = Vec::with_capacity(meta.group_keys.len().saturating_add(1));
    identity.push(
        payload
            .get(&meta.bucket_expr)
            .ok_or_else(|| "rollup row is missing its bucket".to_string())?,
    );
    for key in &meta.group_keys {
        identity.push(
            payload
                .get(key)
                .ok_or_else(|| format!("rollup row is missing group key '{key}'"))?,
        );
    }
    let encoded = serde_json::to_vec(&identity).map_err(|error| error.to_string())?;
    let id_capacity = encoded
        .len()
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add("rollup-key-".len()))
        .ok_or_else(|| "rollup row key size overflow".to_string())?;
    let mut id = String::with_capacity(id_capacity);
    id.push_str("rollup-key-");
    for byte in encoded {
        id.push(HEX[usize::from(byte >> 4)] as char);
        id.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    Ok(id)
}

/// Derives the stable row id for one incremental group (bucket plus partition).
///
/// # Errors
///
/// Returns a message when the bucket cannot be formatted, the rollup has no
/// group key, or the row id cannot be derived.
pub fn stable_group_row_id(
    meta: &RollupMeta,
    bucket_seconds: i64,
    partition: &str,
) -> Result<String, String> {
    stable_group_values_row_id(meta, bucket_seconds, std::iter::once(partition))
}

/// Derives the stable row id for a bucket and its complete group tuple.
/// # Errors
/// Returns a message when the bucket cannot be formatted or the tuple does
/// not supply the definition's group keys.
pub fn stable_group_values_row_id<'a>(
    meta: &RollupMeta,
    bucket_seconds: i64,
    mut partitions: impl Iterator<Item = &'a str>,
) -> Result<String, String> {
    let bucket = bucket_timestamp(bucket_seconds)?;
    let mut payload = serde_json::Map::new();
    payload.insert(meta.bucket_expr.clone(), serde_json::Value::String(bucket));
    let invalid_tuple =
        || "incremental rollup group identity does not match its definition".to_string();
    if meta.group_keys.is_empty() {
        return Err(invalid_tuple());
    }
    for key in &meta.group_keys {
        let value = partitions.next().ok_or_else(invalid_tuple)?;
        payload.insert(key.clone(), serde_json::Value::String(value.to_owned()));
    }
    if partitions.next().is_some() {
        return Err(invalid_tuple());
    }
    stable_row_id(meta, &serde_json::Value::Object(payload))
}

/// Formats a daily or hourly bucket start (Unix seconds) as RFC 3339 UTC text.
///
/// # Errors
///
/// Returns a message when the seconds are outside the timestamp range.
pub fn bucket_timestamp(bucket_seconds: i64) -> Result<String, String> {
    time::OffsetDateTime::from_unix_timestamp(bucket_seconds)
        .map_err(|error| error.to_string())?
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| error.to_string())
}
