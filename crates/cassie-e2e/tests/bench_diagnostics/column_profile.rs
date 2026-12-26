use crate::column_profiles;

#[test]
fn should_preserve_local_column_product_profile() {
    // Arrange
    let profile = column_profiles::Profile::named("100k_256m_local");

    // Act
    let qualifies = profile.is_advantage_profile();

    // Assert
    assert!(qualifies);
    assert!(profile.local);
    assert_eq!(profile.fact_rows, 100_000);
    assert_eq!(profile.query_budget, 256 * 1024 * 1024);
}
