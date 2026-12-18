use super::DiagnosticError;

#[test]
fn should_preserve_diagnostic_detail_hint_and_position() {
    // Arrange
    let diagnostic = DiagnosticError::new("22000", "invalid");
    // Act
    let diagnostic = diagnostic
        .with_detail("bad value")
        .with_hint("try another value")
        .with_position(7);
    // Assert
    assert_eq!(diagnostic.detail.as_deref(), Some("bad value"));
    assert_eq!(diagnostic.hint.as_deref(), Some("try another value"));
    assert_eq!(diagnostic.position, Some(7));
}
