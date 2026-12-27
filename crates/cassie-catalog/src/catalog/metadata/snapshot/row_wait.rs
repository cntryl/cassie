//! Controlled retention and equality for a row waiter's target constraints.

use std::time::Duration;

use super::{Catalog, ExactMetadataEq, HeapBytes};
use crate::catalog::{name_matches, CollectionMeta, FieldConstraint};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

impl Catalog {
    pub fn visit_referencing_constraints(
        &self,
        referenced_table: &str,
        controls: &QueryExecutionControls,
        mut visit: impl FnMut(&CollectionMeta, &FieldConstraint) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        controls.check_interruption()?;
        for collection in self.referencing_tables(referenced_table).iter() {
            self.with_row_constraints(&collection.name, controls, |constraints| {
                for constraint in constraints.into_iter().flatten() {
                    controls.check_interruption()?;
                    if constraint
                        .references_table
                        .as_deref()
                        .is_some_and(|table| table.eq_ignore_ascii_case(referenced_table))
                    {
                        visit(collection, constraint)?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn row_constraint_retained_bytes(
        constraint: &FieldConstraint,
        controls: &QueryExecutionControls,
    ) -> Result<usize, CassieError> {
        constraint.heap_bytes(&super::SnapshotCaptureControls(controls))
    }

    #[must_use]
    pub fn shares_row_constraint_store(&self, other: &Self) -> bool {
        self.state
            .objects()
            .constraints
            .shares_backing_with(&other.state.objects().constraints)
    }

    pub fn retain_row_constraints(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(Vec<FieldConstraint>, QueryMemoryReservation), CassieError> {
        self.with_row_constraints(collection, controls, |constraints| {
            let bytes = constraints.map_or(Ok(0), |items| {
                items.heap_bytes(&super::SnapshotCaptureControls(controls))
            })?;
            let memory = controls.reserve_query_memory(bytes)?;
            Ok((constraints.cloned().unwrap_or_default(), memory))
        })
    }

    pub fn matches_row_constraints(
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
                if !left.exact_eq(right, &super::SnapshotCaptureControls(controls))? {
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
        crate::catalog::metadata::record_constraint_list_read();
        let constraints = loop {
            controls.check_interruption()?;
            if let Some(constraints) = self
                .state
                .objects()
                .constraints
                .try_read_for(Duration::from_millis(2))
            {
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
