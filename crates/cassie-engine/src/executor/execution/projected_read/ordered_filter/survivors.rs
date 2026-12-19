//! Keep the ordered filter's survivor rows and their slot reservation together.
use crate::executor::batch::BatchRow;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::CassieError;

pub(super) struct OrderedSurvivors {
    rows: Vec<BatchRow>,
    slots: QueryMemoryReservation,
}

impl OrderedSurvivors {
    pub(super) fn new(controls: &QueryExecutionControls) -> Result<Self, CassieError> {
        Ok(Self {
            rows: Vec::new(),
            slots: controls.reserve_query_memory(0)?,
        })
    }

    pub(super) fn try_push(&mut self, row: BatchRow) -> Result<(), CassieError> {
        // Rows already own their own payload leases. Grow only the directory,
        // keeping its old allocation admitted while the replacement is built.
        grow_vec(&mut self.rows, 1, &mut self.slots)?;
        self.rows.push(row);
        Ok(())
    }

    pub(super) fn into_parts(self) -> (Vec<BatchRow>, QueryMemoryReservation) {
        (self.rows, self.slots)
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;
    use std::time::Instant;

    use super::*;
    use crate::config::CassieRuntimeLimits;

    const SLOT_BYTES: usize = size_of::<BatchRow>();
    const GROWTH_OVERLAP: usize = (4 + 8) * SLOT_BYTES;

    fn four_survivors(budget: usize) -> (QueryExecutionControls, OrderedSurvivors) {
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let mut survivors = OrderedSurvivors::new(&controls).expect("survivors");
        for _ in 0..4 {
            survivors
                .try_push(BatchRow::new(Vec::new()))
                .expect("initial slot admitted");
        }
        (controls, survivors)
    }

    #[test]
    fn should_refuse_survivor_growth_without_room_for_both_backings() {
        // Arrange
        let (controls, mut survivors) = four_survivors(GROWTH_OVERLAP - 1);

        // Act
        let result = survivors.try_push(BatchRow::new(Vec::new()));

        // Assert
        assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
        let (rows, slots) = survivors.into_parts();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.capacity(), 4);
        assert_eq!(controls.current_query_memory_bytes(), 4 * SLOT_BYTES);
        drop(rows);
        drop(slots);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_charge_survivor_backing_at_growth_boundary() {
        // Arrange
        let (controls, mut survivors) = four_survivors(GROWTH_OVERLAP);

        // Act
        survivors
            .try_push(BatchRow::new(Vec::new()))
            .expect("both backings fit");

        // Assert
        let (rows, slots) = survivors.into_parts();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows.capacity(), 8);
        assert_eq!(controls.peak_query_memory_bytes(), GROWTH_OVERLAP);
        assert_eq!(controls.current_query_memory_bytes(), 8 * SLOT_BYTES);
        drop(rows);
        drop(slots);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
