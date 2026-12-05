//! Controlled retention and equality for a row waiter's target constraints.

use std::sync::Arc;
use std::time::Duration;

use super::{CassieError, Catalog, ExactMetadataEq, HeapBytes};
use crate::catalog::{name_matches, FieldConstraint};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};

impl Catalog {
    pub(crate) fn shares_row_constraint_store(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.constraints, &other.constraints)
    }

    pub(crate) fn retain_row_constraints(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(Vec<FieldConstraint>, QueryMemoryReservation), CassieError> {
        self.with_row_constraints(collection, controls, |constraints| {
            let bytes = constraints.map_or(Ok(0), |items| items.heap_bytes(controls))?;
            let memory = controls.reserve_query_memory(bytes)?;
            Ok((constraints.cloned().unwrap_or_default(), memory))
        })
    }

    pub(crate) fn matches_row_constraints(
        &self,
        collection: &str,
        expected: &[FieldConstraint],
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        self.with_row_constraints(collection, controls, |current| {
            let current = current.map_or(&[][..], Vec::as_slice);
            if current.len() != expected.len() {
                return Ok(false);
            }
            for (left, right) in expected.iter().zip(current) {
                if !left.exact_eq(right, controls)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }

    fn with_row_constraints<T>(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
        inspect: impl FnOnce(Option<&Vec<FieldConstraint>>) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        let constraints = loop {
            controls.check_interruption()?;
            if let Some(constraints) = self.constraints.try_read_for(Duration::from_millis(2)) {
                break constraints;
            }
        };
        let current = constraints.get(collection).or_else(|| {
            constraints
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, constraints)| constraints)
        });
        inspect(current)
    }
}
