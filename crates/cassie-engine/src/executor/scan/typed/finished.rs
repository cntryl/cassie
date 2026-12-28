use super::{DataType, QueryError, TypedBatch, TypedScanStream};
use crate::runtime::finished_inputs::InputView;
use crate::CassieError;

pub(super) enum Scan {
    Fresh,
    Done { _lease: Option<InputView> },
}

impl TypedScanStream<'_> {
    pub(crate) fn enable_finished_heap_input(&mut self) {
        let runtime = &self.cassie.runtime;
        if runtime.finished_inputs.diagnostic_enabled()
            && runtime.can_retain_inputs(self.controls)
            && !self.schema.is_empty()
            && self.schema.iter().all(|(_, kind)| {
                matches!(kind, DataType::SmallInt | DataType::Int | DataType::BigInt)
            })
        {
            self.finished = Some(Scan::Fresh);
        }
    }

    pub(super) fn next_finished_batch(
        &mut self,
        max_rows: usize,
    ) -> Result<Option<TypedBatch>, QueryError> {
        if matches!(self.finished, Some(Scan::Done { .. })) {
            return Ok(None);
        }
        self.finished = None;
        if self.cached_filter.is_some() {
            return self.next_heap_batch(max_rows);
        }
        let Some(version) = self.prepare_finished_input() else {
            return self.next_heap_batch(max_rows);
        };
        let cache = &self.cassie.runtime.finished_inputs;
        match cache.lookup_bounded(version, &self.schema, self.controls, max_rows) {
            Ok(Some(view)) => {
                let batch = view.batch().clone();
                self.finished = Some(Scan::Done { _lease: Some(view) });
                return Ok(Some(batch));
            }
            Ok(None) | Err(CassieError::ResourceLimit(_)) => {}
            Err(error) => return Err(error.into()),
        }
        let batch = self.next_heap_batch(max_rows)?;
        if let Some(batch) = &batch {
            if self.finished_input_exhausted() {
                let lease = cache.observe_complete_scan(version, batch, self.controls);
                self.finished = Some(Scan::Done { _lease: lease });
            }
        }
        Ok(batch)
    }
}
