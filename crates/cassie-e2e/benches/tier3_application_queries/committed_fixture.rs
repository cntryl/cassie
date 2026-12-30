use super::application_fixture::{select, sha256, Workload};

// Seed-42 snapshot shared with the PostgreSQL comparison. See tools/parity/README.md.
pub(super) const FIXTURES: &[u8] = include_bytes!("fixtures.json");
pub(super) const FIXTURE_SHA256: &str =
    "449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228";

pub(super) fn workloads(filter: Option<&str>) -> Vec<Workload> {
    assert_eq!(
        sha256(FIXTURES),
        FIXTURE_SHA256,
        "application fixture differs from the seed 42 comparison"
    );
    let data = serde_json::from_slice(FIXTURES).expect("decode application fixtures");
    select(data, filter).expect("select application queries")
}
