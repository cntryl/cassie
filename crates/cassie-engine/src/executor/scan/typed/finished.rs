use super::{DataType, QueryError, TypedBatch, TypedScanStream};
use crate::runtime::finished_inputs::{Capture, InputView};
use crate::CassieError;

pub(super) enum Scan {
    Fresh,
    Cold((u32, u64, u32, u64)),
    Collect(Capture),
    Replay {
        view: InputView,
        page: usize,
        offset: usize,
    },
    Done {
        _lease: Option<InputView>,
    },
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
        let cache = &self.cassie.runtime.finished_inputs;
        let mut scan = self.finished.take().expect("enabled diagnostic");
        if matches!(scan, Scan::Fresh) {
            let Some(version) = self.prepare_finished_input() else {
                return self.next_heap_batch(max_rows);
            };
            // The input is unfiltered. The aggregate still evaluates WHERE.
            self.cached_filter = None;
            match cache.lookup_bounded(version, &self.schema, self.controls, Some(max_rows)) {
                Ok(Some(view)) => {
                    scan = Scan::Replay {
                        view,
                        page: 0,
                        offset: 0,
                    };
                }
                Ok(None) | Err(CassieError::ResourceLimit(_)) => {
                    scan = cache
                        .begin_capture(version, &self.schema, self.controls)
                        .map_or(Scan::Cold(version), Scan::Collect);
                }
                Err(error) => return Err(error.into()),
            }
        }
        if let Scan::Replay {
            view,
            mut page,
            mut offset,
        } = scan
        {
            let Some(batch) = view.page(page) else {
                self.finished = Some(Scan::Done { _lease: Some(view) });
                return Ok(None);
            };
            let rows = max_rows.min(batch.len() - offset);
            let output = batch.slice(self.controls, offset, rows)?;
            self.controls
                .statement_work()
                .record_typed_transport(cassie_runtime::controls::TypedTransport::Replay);
            offset += rows;
            if offset == batch.len() {
                page += 1;
                offset = 0;
            }
            self.finished = Some(Scan::Replay { view, page, offset });
            return Ok(Some(output));
        }
        if matches!(scan, Scan::Done { .. }) {
            self.finished = Some(scan);
            return Ok(None);
        }
        let batch = self.next_heap_batch(max_rows)?;
        // A page that fills the demand needs one more read to establish EOF.
        // Only a proven lane cursor can certify the entire input.
        if self.lane_slots.is_none()
            || batch
                .as_ref()
                .is_some_and(|input| input.finished_bytes(self.controls).is_none())
        {
            return Ok(batch);
        }
        let exhausted = self.finished_input_exhausted();
        self.finished = match scan {
            Scan::Cold(version) if exhausted => {
                let _ = cache.remember(version, &self.schema, self.controls);
                Some(Scan::Done { _lease: None })
            }
            Scan::Cold(version) => Some(Scan::Cold(version)),
            Scan::Collect(mut capture) => {
                if batch
                    .as_ref()
                    .is_some_and(|input| capture.append(input, self.controls).is_none())
                {
                    return Ok(batch);
                }
                if exhausted {
                    Some(Scan::Done {
                        _lease: Some(capture.publish(cache)),
                    })
                } else {
                    Some(Scan::Collect(capture))
                }
            }
            _ => unreachable!("the scan is collecting a complete input"),
        };
        Ok(batch)
    }
}
