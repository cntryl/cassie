use std::{cell::RefCell, hint::black_box, time::Instant};

use cassie_bench_support::stress;
use cassie_core::types::Value;
use cassie_executor::{aggregate::numeric::NumericSum, validity::Validity, IntegerLanes};

use super::subsystem_case;

#[derive(Clone, Copy)]
enum Selection {
    Dense,
    Null,
    Gapped,
    Duplicate,
}

struct LaneFixture {
    values: Vec<i64>,
    flags: Vec<bool>,
    positions: Option<Vec<usize>>,
}

impl LaneFixture {
    fn lane_count(&self) -> usize {
        self.positions.as_ref().map_or(self.values.len(), Vec::len)
    }

    fn collect(&self) -> (Value, usize) {
        let validity = Validity::from_flags(&self.flags);
        let lanes = IntegerLanes::new(
            &self.values,
            &validity,
            self.positions.as_deref(),
            self.lane_count(),
        );
        let mut sum = NumericSum::default();
        let mut valid = 0;
        lanes
            .try_for_each_valid::<()>(
                |_| Ok(()),
                |value| {
                    sum.add_int(value);
                    valid += 1;
                    Ok(())
                },
            )
            .expect("whole integer lane pipeline");
        (sum.finish_value().expect("exact integer total"), valid)
    }
}

fn should_match_position_oracle(fixture: &LaneFixture) {
    // Arrange
    let logical_positions = fixture
        .positions
        .clone()
        .unwrap_or_else(|| (0..fixture.values.len()).collect());
    let expected_values = logical_positions
        .iter()
        .filter(|&&position| fixture.flags[position])
        .map(|&position| fixture.values[position])
        .collect::<Vec<_>>();
    let validity = Validity::from_flags(&fixture.flags);
    let lanes = IntegerLanes::new(
        &fixture.values,
        &validity,
        fixture.positions.as_deref(),
        fixture.lane_count(),
    );
    let mut observed_checks = Vec::new();
    let mut observed_values = Vec::new();

    // Act
    lanes
        .try_for_each_valid::<()>(
            |position| {
                observed_checks.push(position);
                Ok(())
            },
            |value| {
                observed_values.push(value);
                Ok(())
            },
        )
        .expect("visit selected lanes");
    let aggregate = fixture.collect();

    // Assert
    assert!(observed_checks.into_iter().eq(0..logical_positions.len()));
    assert_eq!(observed_values, expected_values);
    assert_eq!(
        aggregate,
        (
            Value::Int64(expected_values.iter().sum()),
            expected_values.len()
        )
    );
}

fn should_stop_at_the_first_logical_check_or_visiting_error() {
    // Arrange
    let values = [10, 20, 30, 40];
    let validity = Validity::from_flags(&[true, false, true, false]);
    let positions = [2, 1, 2, 0, 3];
    let lanes = IntegerLanes::new(&values, &validity, Some(&positions), positions.len());

    for check_error in [true, false] {
        let events = RefCell::new(Vec::new());
        let expected = if check_error {
            vec![("check", 0), ("visit", 30), ("check", 1)]
        } else {
            vec![("check", 0), ("visit", 30)]
        };

        // Act
        let outcome = lanes.try_for_each_valid(
            |position| {
                events
                    .borrow_mut()
                    .push(("check", i64::try_from(position).expect("tiny fixture")));
                if check_error && position == 1 {
                    Err("check")
                } else {
                    Ok(())
                }
            },
            |value| {
                events.borrow_mut().push(("visit", value));
                if check_error {
                    Ok(())
                } else {
                    Err("visit")
                }
            },
        );

        // Assert
        assert_eq!(outcome, Err(if check_error { "check" } else { "visit" }));
        assert_eq!(events.into_inner(), expected);
    }
}

fn fixture(shape: Selection, len: usize) -> LaneFixture {
    let flags = (0..len)
        .map(|index| match shape {
            Selection::Dense => true,
            Selection::Null => false,
            Selection::Gapped | Selection::Duplicate => !index.is_multiple_of(3),
        })
        .collect();
    let values = (0..len)
        .map(|index| i64::try_from(index).expect("fixture domain") * 17 - 1_000)
        .collect();
    let positions = match shape {
        Selection::Dense | Selection::Null => None,
        Selection::Gapped => Some((1..len).step_by(7).collect()),
        Selection::Duplicate => Some((0..len).map(|index| (index / 2 * 43 + 11) % len).collect()),
    };
    LaneFixture {
        values,
        flags,
        positions,
    }
}

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    for (scale, len, shape) in [
        ("256-dense", 256, Selection::Dense),
        ("2048-null", 2_048, Selection::Null),
        ("2048-gapped", 2_048, Selection::Gapped),
        ("2048-duplicate", 2_048, Selection::Duplicate),
    ] {
        let case = subsystem_case("executor_integer_pipeline", scale, len);
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let fixture = fixture(shape, len);
        should_match_position_oracle(&fixture);
        should_stop_at_the_first_logical_check_or_visiting_error();
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("logical_lanes", fixture.lane_count().to_string())
            .parameter("operations_per_invocation", "1"),
            128,
            || {
                black_box(black_box(&fixture).collect());
                1
            },
        );
    }
}
