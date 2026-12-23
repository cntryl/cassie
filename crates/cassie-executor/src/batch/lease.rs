//! Keeps the memory charged to rows equal to what those rows hold.
use std::mem::size_of;
use std::sync::Arc;

use super::{Batch, BatchRow, OperatorMemory};
use cassie_core::types::{ColumnName, DataType};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
use cassie_runtime::CassieError;

/// A shared reservation's own allocation.
const LEASE_BYTES: usize = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();

/// Attaches one reservation to many rows. Neighbouring rows that arrive with
/// the same owners share one link to it instead of allocating one each.
pub struct LeaseAttacher {
    controls: Arc<QueryExecutionControls>,
    reservation: Arc<QueryMemoryReservation>,
    last: Option<Link>,
}

struct Link {
    operator: Option<Arc<OperatorMemory>>,
    query: Option<Arc<QueryMemoryReservation>>,
    attached: Option<Arc<OperatorMemory>>,
}

impl LeaseAttacher {
    #[must_use]
    pub fn new(
        controls: &QueryExecutionControls,
        reservation: Arc<QueryMemoryReservation>,
    ) -> Self {
        Self {
            controls: Arc::new(controls.clone()),
            reservation,
            last: None,
        }
    }

    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn attach(&mut self, row: &mut BatchRow) -> Result<(), CassieError> {
        if let Some(link) = self.last.as_ref().filter(|link| {
            same(link.operator.as_ref(), row.operator_memory.as_ref())
                && same(link.query.as_ref(), row.query_memory.as_ref())
        }) {
            if self.controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            row.operator_memory.clone_from(&link.attached);
            return Ok(());
        }
        let (operator, query) = (row.operator_memory.clone(), row.query_memory.clone());
        row.attach_operator_memory_shared(&self.controls, Arc::clone(&self.reservation))?;
        self.last = Some(Link {
            operator,
            query,
            attached: row.operator_memory.clone(),
        });
        Ok(())
    }
}

fn same<T>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        _ => false,
    }
}

/// Measures rows one after another. What a row shares with the one before it
/// (names, shape, type list, outer row) was counted there and is not again.
#[derive(Default)]
pub struct RowMeter<'a> {
    previous: Option<&'a BatchRow>,
}

impl<'a> RowMeter<'a> {
    /// What `row` adds to the rows measured before it, whoever is charged for it.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn bytes(&mut self, row: &'a BatchRow) -> Result<usize, CassieError> {
        let previous = self.previous.replace(row);
        let mut bytes = add(size_of::<BatchRow>(), row.untyped_body_bytes()?)?;
        bytes = add(bytes, row.pending_lookup_bytes()?)?;
        for (position, (name, _)) in row.values.iter().enumerate() {
            let shared = previous
                .and_then(|previous| previous.values.get(position))
                .is_some_and(|(previous, _)| previous.shares_text(name));
            if !shared {
                bytes = add(bytes, ColumnName::text_bytes(name.len()))?;
            }
        }
        if let Some(shape) = row.shape.get().filter(|shape| shape.is_shared()) {
            if !same(previous.and_then(|row| row.shape.get()), Some(shape)) {
                bytes = add(bytes, shape.heap_bytes()?)?;
            }
        }
        if let Some(types) = &row.data_types {
            if !same(
                previous.and_then(|row| row.data_types.as_ref()),
                Some(types),
            ) {
                bytes = add(bytes, type_list_bytes(types)?)?;
            }
        }
        if let Some(outer) = &row.outer_scope {
            if !same(
                previous.and_then(|row| row.outer_scope.as_ref()),
                Some(outer),
            ) {
                bytes = add(bytes, outer.unleased_body_bytes()?)?;
            }
        }
        Ok(bytes)
    }
}

/// What `rows` hold themselves, whoever is charged for it.
///
/// # Errors
/// Returns retained-memory accounting overflow.
pub fn rows_bytes<'a>(rows: impl IntoIterator<Item = &'a BatchRow>) -> Result<usize, CassieError> {
    let mut meter = RowMeter::default();
    rows.into_iter()
        .try_fold(0, |bytes, row| add(bytes, meter.bytes(row)?))
}

/// A shared type list's own allocations.
///
/// # Errors
/// Returns retained-memory accounting overflow.
pub(super) fn type_list_bytes(types: &Vec<DataType>) -> Result<usize, CassieError> {
    let header = size_of::<Vec<DataType>>() + 2 * size_of::<usize>();
    types.iter().try_fold(
        add(header, mul(types.capacity(), size_of::<DataType>())?)?,
        |bytes, data_type| add(bytes, data_type_clone_bytes(data_type)?),
    )
}

/// Replaces every lease the rows carry with one for exactly what they hold.
///
/// An operator that drops, narrows or rebuilds rows calls this so the query
/// gets back what its input no longer needs. The leases the rows arrive with
/// pay for the new one first, together with `held`, which is what the operator
/// reserved for its output. An outer row keeps its own leases.
///
/// # Errors
/// Returns a resource-limit error when the rows hold more than they were
/// charged for and the budget cannot cover the difference. The rows are then
/// dropped before the memory they were charged for is released.
pub fn settle(
    controls: &QueryExecutionControls,
    batches: &mut Vec<Batch>,
    held: Option<QueryMemoryReservation>,
) -> Result<(), CassieError> {
    let result = try_settle(controls, batches, held);
    if result.is_err() {
        batches.clear();
    }
    result
}

fn try_settle(
    controls: &QueryExecutionControls,
    batches: &mut [Batch],
    held: Option<QueryMemoryReservation>,
) -> Result<(), CassieError> {
    // The lease covers one slot for each row, so the slots of dropped rows go.
    batches.iter_mut().for_each(Vec::shrink_to_fit);
    if batches.iter().all(Vec::is_empty) {
        return Ok(());
    }
    let needed = add(LEASE_BYTES, rows_bytes(batches.iter().flatten())?)?;
    let mut pool = match held {
        Some(held) if held.belongs_to(controls) => held,
        _ => controls.reserve_query_memory(0)?,
    };
    // Downstream operators read the presence of operator memory as the origin
    // of a row, so rows that had some keep some.
    let mut operator_rows = false;
    let mut leases = Leases::default();
    for row in batches.iter_mut().flatten() {
        if let Some(lease) = row.query_memory.take() {
            leases.release(lease, &mut pool, controls);
        }
        if let Some(node) = row.operator_memory.take() {
            operator_rows = true;
            leases.release_node(node, &mut pool, controls);
        }
    }
    leases.finish(&mut pool, controls);
    if pool.bytes() >= needed {
        pool.shrink_to(needed);
    } else {
        pool.try_grow(needed - pool.bytes())?;
    }
    let lease = Arc::new(pool);
    if operator_rows {
        let mut attacher = LeaseAttacher::new(controls, lease);
        for row in batches.iter_mut().flatten() {
            attacher.attach(row)?;
        }
    } else {
        for row in batches.iter_mut().flatten() {
            row.query_memory = Some(Arc::clone(&lease));
        }
    }
    Ok(())
}

/// Leases given up by rows. The last holder's reservation moves into the pool;
/// one that is still shared stays charged to whoever else holds it.
#[derive(Default)]
struct Leases {
    query: Option<Arc<QueryMemoryReservation>>,
    node: Option<Arc<OperatorMemory>>,
}

impl Leases {
    /// Rows next to each other mostly share a lease, so one is kept back until
    /// a different one arrives and the rows between them have let go of it.
    fn release(
        &mut self,
        lease: Arc<QueryMemoryReservation>,
        pool: &mut QueryMemoryReservation,
        controls: &QueryExecutionControls,
    ) {
        if same(self.query.as_ref(), Some(&lease)) {
            return;
        }
        if let Some(previous) = self.query.replace(lease) {
            absorb(previous, pool, controls);
        }
    }

    fn release_node(
        &mut self,
        node: Arc<OperatorMemory>,
        pool: &mut QueryMemoryReservation,
        controls: &QueryExecutionControls,
    ) {
        if same(self.node.as_ref(), Some(&node)) {
            return;
        }
        if let Some(previous) = self.node.replace(node) {
            absorb_node(previous, pool, controls);
        }
    }

    fn finish(self, pool: &mut QueryMemoryReservation, controls: &QueryExecutionControls) {
        if let Some(node) = self.node {
            absorb_node(node, pool, controls);
        }
        if let Some(lease) = self.query {
            absorb(lease, pool, controls);
        }
    }
}

fn absorb(
    lease: Arc<QueryMemoryReservation>,
    pool: &mut QueryMemoryReservation,
    controls: &QueryExecutionControls,
) {
    if let Some(lease) = Arc::into_inner(lease).filter(|lease| lease.belongs_to(controls)) {
        pool.absorb(lease);
    }
}

fn absorb_node(
    node: Arc<OperatorMemory>,
    pool: &mut QueryMemoryReservation,
    controls: &QueryExecutionControls,
) {
    // Nodes link to earlier operators' nodes, however long the plan is.
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        let Some((parents, reservation)) = Arc::into_inner(node).map(OperatorMemory::into_leases)
        else {
            continue;
        };
        pending.extend(parents.into_iter().flatten());
        if let Some(reservation) = reservation {
            absorb(reservation, pool, controls);
        }
    }
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
