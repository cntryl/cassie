use super::*;
use crate::config::CassieRuntimeLimits;
use crate::types::composite::CompositeType;
use std::time::Instant;

#[test]
fn should_hold_normal_composite_text_and_binary_decode_admission_until_release() {
    // Arrange
    let record = RecordParameter {
        descriptor: CompositeRef::new(CompositeType::anonymous(vec![DataType::Text])),
        is_array: false,
    };
    let text = b"(test)";
    let mut binary = [1_i32, 25, 4]
        .into_iter()
        .flat_map(i32::to_be_bytes)
        .collect::<Vec<_>>();
    binary.extend_from_slice(b"test");
    let binary_peak = binary_record_bytes(&binary, &record.descriptor).expect("valid record");

    for (source, format, peak) in [
        (text.as_slice(), 0, text.len()),
        (binary.as_slice(), 1, binary_peak),
    ] {
        for shortfall in [0, 1] {
            let input = source.to_vec();
            let controls = QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: input.len() + peak - shortfall,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            );
            let raw = controls
                .reserve_query_memory(input.len())
                .expect("raw input");

            // Act
            let decoded = decode(Some(&input), format, &record, 0, &controls);
            drop(input);
            drop(raw);

            // Assert
            if shortfall == 0 {
                let decoded = decoded.expect("composite decode fits");
                let Value::String(retained) = &decoded.value else {
                    panic!("composite remains literal text");
                };
                assert_eq!(retained, "(test)");
                assert_eq!(controls.current_query_memory_bytes(), retained.capacity());
                drop(decoded);
            } else {
                assert!(matches!(decoded, Err(error) if error.pg_error.code == "54000"));
            }
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}
