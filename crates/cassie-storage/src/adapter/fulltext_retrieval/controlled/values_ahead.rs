//! One stored value for each candidate document, several documents at a time.

use std::collections::VecDeque;

use bytes::Bytes;

use super::{CassieError, ControlledCandidateDocumentContext};
use crate::adapter::documents::{ReadAhead, DOCUMENT_BATCH_ROWS};

#[cfg(test)]
thread_local! {
    static VALUE_READ_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static VALUES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_value_read_call(values: usize) {
    #[cfg(not(test))]
    let _ = values;
    #[cfg(test)]
    {
        VALUE_READ_CALLS.set(VALUE_READ_CALLS.get() + 1);
        VALUES_READ.set(VALUES_READ.get() + values);
    }
}

/// Values are read ahead only while query memory admits their stored bytes.
/// Otherwise each value is read on its own. So are all later values once the
/// request needed the memory of values read ahead: reading ahead again would
/// fetch the same values again and again.
pub(super) struct ValuesAhead {
    ahead: ReadAhead,
    fetched: VecDeque<Option<Bytes>>,
    is_stopped: bool,
}

impl ValuesAhead {
    pub(super) fn new() -> Self {
        Self {
            ahead: ReadAhead::new(),
            fetched: VecDeque::new(),
            is_stopped: false,
        }
    }

    /// The value under the `key` of `id`. `rest` holds the documents that are
    /// asked for next, in order.
    pub(super) fn next<'i>(
        &mut self,
        context: &ControlledCandidateDocumentContext<'_>,
        id: &'i str,
        rest: impl Iterator<Item = &'i str>,
        key: impl Fn(&str) -> Vec<u8>,
    ) -> Result<Option<Bytes>, CassieError> {
        let controls = Some(context.controls);
        self.give_back(context);
        if self.fetched.is_empty() && !self.is_stopped {
            let rows = self.ahead.rows(controls, DOCUMENT_BATCH_ROWS);
            if rows > 1 {
                let ids = std::iter::once(id).chain(rest).take(rows);
                self.fetch(context, &ids.map(&key).collect::<Vec<_>>())?;
            }
        }
        if let Some(value) = self.fetched.pop_front() {
            self.ahead.release(stored_bytes(value.as_ref()));
            return Ok(value);
        }
        count_value_read_call(1);
        let value = context.tx.get(&key(id)).map_err(CassieError::from)?;
        self.ahead.learn(stored_bytes(value.as_ref()));
        Ok(value)
    }

    /// Drops the values read ahead once the request needs their memory.
    pub(super) fn give_back(&mut self, context: &ControlledCandidateDocumentContext<'_>) {
        if self.ahead.give_back(Some(context.controls)) {
            self.stop();
        }
    }

    /// Drops the values read ahead if `bytes` more do not fit beside them.
    pub(super) fn make_room(
        &mut self,
        context: &ControlledCandidateDocumentContext<'_>,
        bytes: usize,
    ) {
        if self.ahead.make_room(Some(context.controls), bytes) {
            self.stop();
        }
    }

    fn stop(&mut self) {
        self.fetched.clear();
        self.is_stopped = true;
    }

    fn fetch(
        &mut self,
        context: &ControlledCandidateDocumentContext<'_>,
        keys: &[Vec<u8>],
    ) -> Result<(), CassieError> {
        if keys.len() < 2 {
            return Ok(());
        }
        let read = || {
            let keys = keys.iter().map(Vec::as_slice).collect::<Vec<_>>();
            count_value_read_call(keys.len());
            context.tx.batch_get(&keys).map_err(CassieError::from)
        };
        let controls = Some(context.controls);
        let size = |value: &Option<Bytes>| stored_bytes(value.as_ref());
        let values = self.ahead.read(controls, keys.len(), size, read)?;
        self.fetched.extend(values);
        Ok(())
    }
}

fn stored_bytes(value: Option<&Bytes>) -> usize {
    value.map_or(0, Bytes::len)
}

#[cfg(test)]
#[path = "values_ahead_tests.rs"]
mod tests;
