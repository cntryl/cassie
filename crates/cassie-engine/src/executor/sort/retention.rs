use crate::executor::QueryError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SortRetentionPhase {
    RunBacking,
    HeapBacking,
    SemanticPart,
    TieKey,
}

/// A private observation hook scoped to one invocation of a controlled sort.
#[derive(Default)]
pub(super) struct SortRetentionContext<'a> {
    probe: Option<&'a dyn Fn(SortRetentionPhase) -> Result<(), QueryError>>,
    _lifetime: std::marker::PhantomData<&'a ()>,
}

#[cfg(test)]
impl<'a> SortRetentionContext<'a> {
    #[cfg(test)]
    pub(super) fn with_probe(
        probe: &'a dyn Fn(SortRetentionPhase) -> Result<(), QueryError>,
    ) -> Self {
        Self {
            probe: Some(probe),
            _lifetime: std::marker::PhantomData,
        }
    }
}

impl SortRetentionContext<'_> {
    pub(super) fn before(&self, phase: SortRetentionPhase) -> Result<(), QueryError> {
        if let Some(probe) = self.probe {
            return probe(phase);
        }
        let _ = phase;
        Ok(())
    }
}
