//! Detects a serialized statement that embeds an enum type descriptor, so a
//! view whose bound definition names the enum is reported as its dependent.

/// Whether a serialized statement embeds the descriptor of the enum `oid`.
#[must_use]
pub fn mentions_enum(node: &serde_json::Value, oid: u32) -> bool {
    match node {
        serde_json::Value::Object(object) => {
            object.get("enum").is_some_and(|descriptor| {
                descriptor.get("members").is_some()
                    && descriptor.get("oid").and_then(serde_json::Value::as_u64)
                        == Some(u64::from(oid))
            }) || object.values().any(|child| mentions_enum(child, oid))
        }
        serde_json::Value::Array(items) => items.iter().any(|child| mentions_enum(child, oid)),
        _ => false,
    }
}

#[cfg(test)]
#[path = "enum_descriptor_reference_tests.rs"]
mod tests;
