use crate::executor::semantic::SemanticValue;
use crate::types::Value;

/// Bytes of what an update or merge replaced, and of what it put there.
#[derive(Clone, Copy, Default)]
pub(in crate::executor::execution) struct RetainedChange {
    pub(super) before: usize,
    pub(super) after: usize,
}

impl RetainedChange {
    pub(super) fn replaced(
        before: Option<&Value>,
        after: &Value,
        old_key: Option<&SemanticValue>,
        new_key: Option<&SemanticValue>,
    ) -> Self {
        Self {
            before: before
                .map_or(0, value_retained_bytes)
                .saturating_add(old_key.map_or(0, SemanticValue::estimated_bytes)),
            after: value_retained_bytes(after)
                .saturating_add(new_key.map_or(0, SemanticValue::estimated_bytes)),
        }
    }

    /// What an accumulator that held `bytes` holds after this change.
    pub(super) fn applied_to(self, bytes: usize) -> usize {
        bytes.saturating_sub(self.before).saturating_add(self.after)
    }

    pub(super) fn absorb(&mut self, other: Self) {
        self.before = self.before.saturating_add(other.before);
        self.after = self.after.saturating_add(other.after);
    }
}

pub(super) fn value_retained_bytes(value: &Value) -> usize {
    #[cfg(test)]
    MEASURED_VALUES.with(|count| count.set(count.get() + 1));
    cassie_runtime::memory::retained::value_clone_bytes(value).unwrap_or(usize::MAX)
}

#[cfg(test)]
thread_local! {
    /// How often this thread measured a value.
    pub(super) static MEASURED_VALUES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
