use super::*;

#[test]
fn should_omit_always_generated_identity_for_user_override() {
    // Arrange
    let columns = vec!["id", "note"];
    let rows = vec![vec![1, 2]];

    // Act
    let result = apply_identity_policy(
        Some(InsertOverriding::User),
        columns,
        rows,
        |field| {
            if *field == "id" {
                Some(IdentityGeneration::Always)
            } else {
                None
            }
        },
        |field| *field,
        |_| false,
    );

    // Assert
    assert_eq!(result, Ok((vec!["note"], vec![vec![2]])));
}
