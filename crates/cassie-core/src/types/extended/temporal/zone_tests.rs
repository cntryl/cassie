use super::{lookup_zone, offset_abbreviation, AbbreviationSet};
use crate::types::extended::temporal::calendar::{fields_to_timestamp, Fields};

fn local(year: i32, month: i32, day: i32, hour: i32, minute: i32) -> i64 {
    fields_to_timestamp(
        &Fields {
            year,
            month,
            day,
            hour,
            minute,
            ..Fields::default()
        },
        None,
    )
    .expect("valid local time")
}

#[test]
fn should_resolve_ambiguous_local_times_like_postgresql() {
    // Arrange
    let zone = lookup_zone("america/new_york").expect("New York zone");

    // Act
    let gap = zone.offset_for_local(local(2024, 3, 10, 2, 30));
    let fold = zone.offset_for_local(local(2024, 11, 3, 1, 30));

    // Assert
    assert_eq!((gap, fold), (-5 * 3600, -5 * 3600));
    assert_eq!(zone.name(), "America/New_York");
}

#[test]
fn should_format_offset_abbreviations() {
    // Arrange
    let offsets = [7 * 3600, -(5 * 3600 + 30 * 60), 0];

    // Act
    let formatted = offsets.map(offset_abbreviation);

    // Assert
    assert_eq!(formatted, ["+07", "-05:30", "+00"]);
    assert_eq!(
        AbbreviationSet::Default.lookup("pst"),
        Some((-8 * 3600, false))
    );
}
