use std::env::VarError;
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::write_report_artifacts;
    use crate::fixture_dir::FixtureDir;
    use std::env::VarError;
    use std::fs;
    use std::path::PathBuf;

    const RAW_EVIDENCE: &[u8] = br#"{"scenario":"mixed"}"#;

    fn evidence_directory() -> (PathBuf, FixtureDir) {
        let path =
            std::env::temp_dir().join(format!("cassie-mixed-artifacts-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).expect("create isolated evidence directory");
        let cleanup = FixtureDir::new(&path);
        (path, cleanup)
    }

    /// Refs #1350
    #[test]
    fn should_retain_raw_evidence_for_native_mixed_pilot() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("mixed.json");

        // Act
        write_report_artifacts(
            &raw,
            RAW_EVIDENCE,
            true,
            &Err(VarError::NotPresent),
            |_, _| {
                panic!("native mixed pilot must only produce raw evidence");
            },
        );

        // Assert
        assert_eq!(fs::read(raw).expect("read raw evidence"), RAW_EVIDENCE);
    }

    /// Refs #1350
    #[test]
    fn should_write_product_receipts_after_raw_mixed_evidence() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("mixed.json");
        let receipt = directory.join("product.json");
        let profile = Ok(String::from("full"));
        let mut raw_seen_by_product = Vec::new();

        // Act
        write_report_artifacts(&raw, RAW_EVIDENCE, true, &profile, |raw_path, profile| {
            raw_seen_by_product =
                fs::read(raw_path).expect("read raw evidence at product publication");
            fs::write(&receipt, profile).expect("write product test receipt");
        });

        // Assert
        assert_eq!(raw_seen_by_product, RAW_EVIDENCE);
        assert_eq!(
            fs::read(receipt).expect("read product test receipt"),
            b"full"
        );
    }

    /// Refs #1350
    #[test]
    fn should_write_only_raw_evidence_for_product_baselines() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("baseline.json");
        let profile = Ok(String::from("full"));

        // Act
        write_report_artifacts(&raw, RAW_EVIDENCE, false, &profile, |_, _| {
            panic!("baseline must only produce raw evidence");
        });

        // Assert
        assert_eq!(fs::read(raw).expect("read raw evidence"), RAW_EVIDENCE);
    }
}
