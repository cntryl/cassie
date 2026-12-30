use std::env::VarError;
use std::path::Path;

pub(super) fn dispatch_selects_qualification(event: &serde_json::Value) -> bool {
    let inputs = &event["inputs"];
    (inputs["metric"] == "non-vector" || inputs["metric"] == "time-series")
        && inputs["profile"] == "full"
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
