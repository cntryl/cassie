use super::{validity::Validity, IntegerLanes};

#[test]
fn should_visit_non_null_values_in_checked_selection_order() {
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

#[test]
fn should_pack_flags_in_lane_order_and_zero_unused_tail_bits() {
    // Arrange
    let mut flags = [false; 129];
    for lane in [0, 62, 63, 64, 66, 127, 128] {
        flags[lane] = true;
    }
    // Act
    let packed = Validity::from_flags(&flags);
    let empty = Validity::from_flags(&[]);
    let valid = Validity::from_flags(&[true; 65]);
    let nulls = Validity::from_flags(&[false; 65]);
    // Assert
    let Validity::Bitmap(words) = packed else {
        panic!("mixed flags require a bitmap")
    };
    assert_eq!(words, [0xc000_0000_0000_0001, 0x8000_0000_0000_0005, 1]);
    assert!(matches!(empty, Validity::AllValid));
    assert!(matches!(valid, Validity::AllValid));
    assert!(matches!(nulls, Validity::AllNull));
}
