use super::{validity::Validity, IntegerLanes};

#[test]
fn should_check_selected_null_lanes_and_visit_values_in_selection_order() {
    // Arrange
    let validity = Validity::from_flags(&[true, false, true]);
    let lanes = IntegerLanes::new(&[4, 6, 8], &validity, Some(&[2, 1, 0]), 3);
    let mut checks = Vec::new();
    let mut seen = Vec::new();

    // Act
    let result = lanes.try_for_each_valid(
        |lane| {
            checks.push(lane);
            Ok::<_, ()>(())
        },
        |value| {
            seen.push(value);
            Ok(())
        },
    );

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(checks, [0, 1, 2]);
    assert_eq!(seen, [8, 4]);
}
