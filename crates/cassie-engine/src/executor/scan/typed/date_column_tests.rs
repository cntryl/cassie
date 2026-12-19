//! A stored DATE column converts each distinct text once and reads as a
//! dictionary of the converted values, however many distinct dates it holds.
use super::lanes::date_column;
use crate::config::CassieRuntimeLimits;
use crate::types::lanes::{LaneValidity, RawLanes};
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn day(lane: usize) -> String {
    format!("2025-{:02}-{:02}", lane % 12 + 1, lane % 28 + 1)
}

fn raw(rows: usize, null_every: usize) -> (RawLanes, Vec<Option<String>>) {
    let texts = (0..rows)
        .map(|lane| (lane % null_every != 0).then(|| day(lane * 7 % 200)))
        .collect::<Vec<_>>();
    let mut bytes = String::new();
    let mut offsets = vec![0];
    for text in &texts {
        bytes.push_str(text.as_deref().unwrap_or(""));
        offsets.push(bytes.len());
    }
    let flags = texts.iter().map(Option::is_some).collect();
    (
        RawLanes::Utf8 {
            bytes,
            offsets,
            validity: LaneValidity::Flags(flags),
        },
        texts,
    )
}

#[test]
fn should_read_many_distinct_dates_as_a_dictionary_with_the_converted_values() {
    // Arrange
    let controls = controls();
    let (raw, texts) = raw(1_000, 9);

    // Act
    let column = date_column(&controls, &DataType::Date, &raw).expect("date column");
    let cells = (0..column.len())
        .map(|lane| {
            column
                .cell(lane)
                .map(crate::executor::typed_batch::Cell::to_owned)
        })
        .collect::<Result<Vec<_>, _>>()
        .expect("cells");

    // Assert
    let expected = texts
        .iter()
        .map(|text| {
            text.as_deref().map_or(Value::Null, |text| {
                crate::types::extended::temporal_date_column_value(text)
                    .map(Value::Typed)
                    .expect("date")
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(cells, expected);
}

#[test]
fn should_resolve_lanes_for_a_fully_valid_date_column_of_many_dates() {
    // Arrange
    let controls = controls();
    let (raw, _) = raw(1_000, 1_000_000);
    let RawLanes::Utf8 { bytes, offsets, .. } = raw else {
        panic!("text lanes");
    };
    let raw = RawLanes::Utf8 {
        bytes,
        offsets,
        validity: LaneValidity::AllValid,
    };

    // Act
    let column = date_column(&controls, &DataType::Date, &raw).expect("date column");

    // Assert
    assert!(column.lanes().is_some());
}
