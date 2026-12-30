use std::env::VarError;
use std::ops::Range;
use std::path::Path;

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QualificationRoute {
    Direct,
    AfterProduct,
}

pub(super) fn qualification_dispatch(event: &serde_json::Value) -> Option<QualificationRoute> {
    let inputs = &event["inputs"];
    match (inputs["metric"].as_str(), inputs["profile"].as_str()) {
        (Some("time-series"), Some("full")) => Some(QualificationRoute::Direct),
        (Some("non-vector"), Some("full")) => Some(QualificationRoute::AfterProduct),
        _ => None,
    }
}

#[derive(Serialize)]
pub(super) struct RetentionSamples<'a, T> {
    pub(super) samples: &'a [T],
    pub(super) window_sample_range: Range<usize>,
    pub(super) shutdown_sample_start: usize,
}

pub(super) fn write_retention_deadline_artifact(path: &Path, evidence: &serde_json::Value) {
    let receipt = serde_json::json!({
        "status": "failed", "error": "DeadlineExceeded", "final_oracle": null,
        "evidence": evidence,
    });
    let bytes = serde_json::to_vec_pretty(&receipt).expect("serialize retention deadline receipt");
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, bytes).expect("write retention deadline receipt");
    std::fs::rename(temporary, path).expect("publish retention deadline receipt");
}

pub(super) fn write_report_artifacts(
    raw_path: &Path,
    raw_bytes: &[u8],
    mixed: bool,
    product_profile: &Result<String, VarError>,
    write_product: impl FnOnce(&Path, &str),
) {
    std::fs::write(raw_path, raw_bytes).expect("write raw mixed campaign evidence");
    if mixed && !matches!(product_profile, Err(VarError::NotPresent)) {
        write_product(
            raw_path,
            product_profile.as_deref().expect("product profile"),
        );
    }
}
