use std::time::Instant;

use crate::app::Cassie;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;

#[must_use]
pub fn health(cassie: &Cassie) -> serde_json::Value {
    cassie.health()
}

#[must_use]
pub fn healthz(cassie: &Cassie) -> serde_json::Value {
    health(cassie)
}

#[must_use]
pub fn readyz(cassie: &Cassie) -> serde_json::Value {
    health(cassie)
}

#[must_use]
pub fn startupz(cassie: &Cassie) -> serde_json::Value {
    health(cassie)
}

#[must_use]
pub fn metrics(cassie: &Cassie) -> serde_json::Value {
    cassie.metrics()
}

/// The exact size of all keys and values by family and category. It reads every
/// one of them, within the query timeout.
pub(crate) fn capacity(
    cassie: &Cassie,
    cancellation: &QueryCancellationHandle,
) -> Result<serde_json::Value, CassieError> {
    let controls = cassie
        .runtime()
        .query_controls_with_cancellation(Instant::now(), cancellation.clone());
    let report = cassie
        .midge
        .capacity_report(Some(&controls.storage_request()))?;
    Ok(serde_json::json!(report))
}

#[must_use]
pub fn liveness(_cassie: &Cassie) -> serde_json::Value {
    serde_json::json!({"ready": true})
}

#[must_use]
pub fn livez(cassie: &Cassie) -> serde_json::Value {
    liveness(cassie)
}

#[must_use]
pub fn targetz(_cassie: &Cassie) -> serde_json::Value {
    serde_json::json!({"ready": true})
}
