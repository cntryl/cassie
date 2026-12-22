//! The resource that tells one server, and one build, from another.

use std::sync::OnceLock;

use opentelemetry::KeyValue;
use opentelemetry_sdk::Resource;

/// Revision the binary was built from, when the build passed one.
const BUILD_REVISION: Option<&str> = option_env!("CASSIE_BUILD_REVISION");

pub(super) fn resource() -> Resource {
    Resource::builder_empty()
        .with_attributes(attributes(
            std::env::var("OTEL_RESOURCE_ATTRIBUTES").ok().as_deref(),
        ))
        .build()
}

/// Only these keys are taken from `OTEL_RESOURCE_ATTRIBUTES`, so nothing else
/// about the host reaches the collector.
pub(super) fn attributes(configured: Option<&str>) -> Vec<KeyValue> {
    let configured = |wanted: &str| {
        configured?
            .split(',')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| key.trim() == wanted)
            .map(|(_, value)| percent_decoded(value.trim()))
            .filter(|value| !value.is_empty())
    };
    let mut attributes = vec![
        KeyValue::new("service.name", "cassie"),
        KeyValue::new(
            "service.version",
            configured("service.version").unwrap_or_else(|| build_version(BUILD_REVISION)),
        ),
        KeyValue::new(
            "service.instance.id",
            configured("service.instance.id").unwrap_or_else(|| process_instance_id().to_owned()),
        ),
    ];
    if let Some(environment) = configured("deployment.environment.name") {
        attributes.push(KeyValue::new("deployment.environment.name", environment));
    }
    attributes
}

pub(super) fn build_version(revision: Option<&str>) -> String {
    let version = env!("CARGO_PKG_VERSION");
    match revision.filter(|revision| !revision.is_empty()) {
        Some(revision) => format!("{version}+{revision}"),
        None => version.to_owned(),
    }
}

/// One random identifier for this process, shared by traces and metrics.
fn process_instance_id() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(|| uuid::Uuid::new_v4().to_string())
}

fn percent_decoded(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = (byte == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        if let Some(decoded) = escaped {
            bytes.push(decoded);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
