use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const OWNER: &str = "tier2_subsystem_storage";
const PHASES: [&str; 12] = [
    "empty_bucket",
    "seed",
    "before",
    "open",
    "before_inventory",
    "live",
    "live_inventory",
    "retired",
    "retired_inventory",
    "close",
    "restore",
    "verified",
];

pub(super) fn selected(event: &Value) -> bool {
    let inputs = &event["inputs"];
    inputs["tier"].as_str() == Some("tier2")
        && inputs["profile"].as_str() == Some("full")
        && inputs["owner"].as_str() == Some(OWNER)
}

pub(super) struct ProbeEvidence {
    pub(super) records: Vec<Value>,
    pub(super) complete: bool,
}

pub(super) fn collect(output: &[u8]) -> ProbeEvidence {
    let mut evidence = ProbeEvidence {
        records: Vec::new(),
        complete: false,
    };
    for (index, line) in output.split_inclusive(|byte| *byte == b'\n').enumerate() {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return evidence;
        };
        let record = if index == 0 {
            setup(&value)
        } else {
            PHASES
                .get(index - 1)
                .and_then(|expected| phase(&value, expected))
        };
        let Some(record) = record else {
            return evidence;
        };
        evidence.records.push(record);
    }
    evidence.complete = evidence.records.len() == PHASES.len() + 1;
    evidence
}

fn setup(value: &Value) -> Option<Value> {
    let bucket = value["bucket"].as_str()?;
    let prefix = value["prefix"].as_str()?;
    if value["provider"].as_str() != Some("sqrzl-s3")
        || value["rows"].as_u64() != Some(256)
        || value["memory_bytes"].as_u64() != Some(14 * 1024)
        || value["disk_bytes"].as_u64() != Some(128 * 1024)
        || !hex_width(bucket.strip_prefix("cassie-scratch-")?, 32)
        || !hex_width(prefix.strip_prefix("probe-")?, 32)
    {
        return None;
    }
    Some(json!({
        "provider": "sqrzl-s3", "bucket": bucket, "prefix": prefix,
        "rows": 256, "memory_bytes": 14 * 1024, "disk_bytes": 128 * 1024,
    }))
}

pub(super) fn hex_width(text: &str, width: usize) -> bool {
    text.len() == width
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn phase(value: &Value, expected: &str) -> Option<Value> {
    if value["phase"].as_str() != Some(expected) {
        return None;
    }
    let mut fields = match expected {
        "before" | "live" | "retired" => storage_observation(value)?,
        "empty_bucket" | "before_inventory" | "live_inventory" | "retired_inventory" => {
            let mut fields = requests(value)?;
            fields.insert(
                "objects".to_owned(),
                Value::Object(objects(&value["objects"])?),
            );
            fields
        }
        "seed" | "restore" => {
            let mut fields = requests(value)?;
            let key = if expected == "seed" {
                "sequence"
            } else {
                "rows"
            };
            fields.extend(numbers(value, &[key])?);
            fields
        }
        "open" | "close" => requests(value)?,
        "verified" => verified(value)?,
        _ => return None,
    };
    fields.insert("phase".to_owned(), json!(expected));
    Some(Value::Object(fields))
}

fn verified(value: &Value) -> Option<Map<String, Value>> {
    if value["rows"].as_u64() != Some(256)
        || value["staging_provider_requests"].as_u64() != Some(0)
        || value["drain_provider_requests"].as_u64() != Some(0)
    {
        return None;
    }
    numbers(
        value,
        &[
            "rows",
            "staging_provider_requests",
            "drain_provider_requests",
        ],
    )
}

fn storage_observation(value: &Value) -> Option<Map<String, Value>> {
    let mut fields = numbers(
        value,
        &[
            "owners",
            "file_bytes",
            "wal_appends",
            "current_sequence",
            "wal_local_durable_seq",
            "wal_cloud_durable_seq",
            "metadata_publications",
            "pending_uploads",
        ],
    )?;
    let ledger = numbers(
        &value["ledger"],
        &[
            "wal_bytes",
            "transaction_spill_bytes",
            "resident_sst_bytes",
            "startup_residue_bytes",
            "flush_staging_reserved_bytes",
            "flush_headroom_reserved_bytes",
            "compaction_staging_reserved_bytes",
            "wal_headroom_reserved_bytes",
            "reservations",
        ],
    )?;
    fields.insert("ledger".to_owned(), Value::Object(ledger));
    Some(fields)
}

fn numbers(value: &Value, names: &[&str]) -> Option<Map<String, Value>> {
    names
        .iter()
        .map(|name| Some(((*name).to_owned(), json!(value[*name].as_u64()?))))
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Method {
    Delete,
    Get,
    Head,
    Post,
    Put,
}

#[derive(Deserialize, Serialize)]
struct Request {
    method: Method,
    status: u64,
    request_body_bytes: u64,
    response_body_bytes: u64,
    transport_error: bool,
    cancelled: bool,
}

fn requests(value: &Value) -> Option<Map<String, Value>> {
    let requests = serde_json::from_value::<Vec<Request>>(value["requests"].clone()).ok()?;
    Some(Map::from_iter([("requests".to_owned(), json!(requests))]))
}

fn objects(value: &Value) -> Option<Map<String, Value>> {
    value
        .as_object()?
        .iter()
        .map(|(name, digest)| {
            let digest = digest.as_str()?;
            hex_width(digest, 64).then(|| {
                (
                    format!("{:x}", Sha256::digest(name.as_bytes())),
                    json!(digest),
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{collect, selected};
    use serde_json::json;

    /// Refs #1674.
    #[test]
    fn should_require_the_explicit_storage_owner_given_a_manual_full_dispatch() {
        // Arrange
        let cases = [
            (
                json!({"inputs": {"tier": "tier2", "profile": "full", "owner": "tier2_subsystem_storage"}}),
                true,
            ),
            (
                json!({"inputs": {"tier": "tier2", "profile": "full", "owner": ""}}),
                false,
            ),
            (
                json!({"inputs": {"tier": "all", "profile": "full", "owner": "tier2_subsystem_storage"}}),
                false,
            ),
            (
                json!({"inputs": {"tier": "tier2", "profile": "smoke", "owner": "tier2_subsystem_storage"}}),
                false,
            ),
            (
                json!({"inputs": {"tier": "tier2", "profile": "full", "owner": "tier2_other"}}),
                false,
            ),
            (json!({}), false),
        ];

        // Act
        let routes = cases.each_ref().map(|(event, _)| selected(event));

        // Assert
        assert_eq!(routes, cases.map(|(_, expected)| expected));
    }

    /// Refs #1674.
    #[test]
    fn should_keep_only_allowlisted_fields_given_partial_provider_evidence() {
        // Arrange
        let setup = json!({
            "provider": "sqrzl-s3",
            "bucket": "cassie-scratch-0123456789abcdef0123456789abcdef",
            "prefix": "probe-0123456789abcdef0123456789abcdef",
            "rows": 256,
            "memory_bytes": 14336,
            "disk_bytes": 131072,
        });
        let request = json!({
            "method": "GET", "status": 200, "request_body_bytes": 0,
            "response_body_bytes": 40, "transport_error": false, "cancelled": false,
        });
        let mut unfiltered = request.clone();
        unfiltered["authorization"] = json!("private fixture sentinel");
        let inventory = json!({
            "phase": "empty_bucket", "objects": {}, "requests": [unfiltered],
        });
        let source = format!("{setup}\n{inventory}\nprivate stderr sentinel\n");

        // Act
        let actual = collect(source.as_bytes());

        // Assert
        assert_eq!(
            actual.records,
            [
                setup,
                json!({"phase": "empty_bucket", "objects": {}, "requests": [request]})
            ]
        );
    }

    /// Refs #1674.
    #[test]
    fn should_reject_a_verification_record_given_missing_provider_phases() {
        // Arrange
        let unattested = br#"{"phase":"verified","rows":256,"staging_provider_requests":0,"drain_provider_requests":0}"#;

        // Act
        let complete = collect(unattested).complete;

        // Assert
        assert!(!complete);
    }
}
