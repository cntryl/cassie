//! Private text owners for pattern preparation and nested scalar handoff.

use super::{check_interruption, resource_limit, CassieError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

/// Pattern text with its admitted memory reservation.
pub struct PatternText {
    text: String,
    memory: Option<QueryMemoryReservation>,
}

/// Incremental pattern-text writer that admits growth before reallocation.
pub struct Writer {
    text: String,
    admitted: usize,
}

impl Writer {
    /// Returns the number of bytes written so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Reports whether no pattern text has been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Appends text, admitting the growth first.
    ///
    /// # Errors
    ///
    /// Returns a resource-limit error when the growth is refused.
    pub fn push_str(&mut self, text: &str) -> Result<(), CassieError> {
        let length = self
            .text
            .len()
            .checked_add(text.len())
            .ok_or_else(|| resource_limit("pattern text size overflow"))?;
        if length > self.admitted {
            return Err(resource_limit(
                "pattern text exceeded pre-admitted capacity",
            ));
        }
        self.text.push_str(text);
        Ok(())
    }

    /// Appends one character, admitting the growth first.
    ///
    /// # Errors
    ///
    /// Returns a resource-limit error when the growth is refused.
    pub fn push(&mut self, character: char) -> Result<(), CassieError> {
        self.push_str(character.encode_utf8(&mut [0; 4]))
    }
}

impl PatternText {
    /// Builds pattern text through a writer with admitted capacity.
    ///
    /// # Errors
    ///
    /// Returns the builder's error or a resource-limit error.
    pub fn build(
        capacity: usize,
        controls: Option<&QueryExecutionControls>,
        build: impl FnOnce(&mut Writer) -> Result<(), CassieError>,
    ) -> Result<Self, CassieError> {
        check_interruption(controls)?;
        let memory = reserve(controls, capacity)?;
        let mut text = String::new();
        text.try_reserve_exact(capacity).map_err(|error| {
            resource_limit(&format!(
                "unable to allocate admitted pattern text: {error}"
            ))
        })?;
        if text.capacity() > capacity {
            return Err(resource_limit(
                "pattern allocator exceeded admitted capacity",
            ));
        }
        let mut writer = Writer {
            text,
            admitted: capacity,
        };
        build(&mut writer)?;
        check_interruption(controls)?;
        Ok(Self {
            text: writer.text,
            memory,
        })
    }

    /// Copies pattern text under admitted memory.
    ///
    /// # Errors
    ///
    /// Returns a cancellation or resource-limit error.
    pub fn copy(
        input: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        Self::build(input.len(), controls, |writer| writer.push_str(input))
    }

    /// Transforms pattern text through a writer with admitted capacity.
    ///
    /// # Errors
    ///
    /// Returns the builder's error or a resource-limit error.
    pub fn transform(
        self,
        capacity: usize,
        controls: Option<&QueryExecutionControls>,
        build: impl FnOnce(&str, &mut Writer) -> Result<(), CassieError>,
    ) -> Result<Self, CassieError> {
        Self::build(capacity, controls, |writer| build(&self.text, writer))
    }

    /// Returns the pattern text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Splits the text from its memory reservation.
    #[must_use]
    pub fn into_parts(self) -> (String, Option<QueryMemoryReservation>) {
        (self.text, self.memory)
    }
}

/// Admits `bytes` of query memory when a budget is configured.
///
/// # Errors
///
/// Returns the cancellation error or a resource-limit error when the budget is exceeded.
pub fn reserve(
    controls: Option<&QueryExecutionControls>,
    bytes: usize,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    check_interruption(controls)?;
    controls
        .map(|controls| controls.reserve_query_memory(bytes))
        .transpose()
}

/// Admits scratch memory for parsing a pattern of `pattern_bytes` bytes.
///
/// # Errors
///
/// Returns a resource-limit error when the bound overflows or the budget is exceeded.
pub fn syntax_scratch(
    pattern_bytes: usize,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    // AST nodes, span metadata, parser/visitor stacks and transition records
    // have a linear source-size envelope in locked regex-syntax 0.8.11.
    // This is not the Unicode-expanded HIR/native compiler workspace bound.
    let bytes = pattern_bytes
        .checked_mul(512)
        .and_then(|bytes| bytes.checked_add(4096))
        .ok_or_else(|| resource_limit("pattern AST workspace size overflow"))?;
    reserve(controls, bytes)
}

#[cfg(test)]
mod tests {
    use super::PatternText;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;

    #[test]
    fn should_keep_pattern_translation_overlap_charged() {
        // Arrange
        let limits = cassie_runtime::controls::ExecutionSettings {
            query_memory_budget_bytes: 7,
            ..cassie_runtime::controls::ExecutionSettings::default()
        };
        let controls = QueryExecutionControls::from_limits(limits, std::time::Instant::now());
        let original = PatternText::copy("abc", Some(&controls)).expect("original admitted text");

        // Act
        let translated = original.transform(4, Some(&controls), |input, writer| {
            writer.push_str(input)?;
            writer.push('!')
        });
        let peak = controls.peak_query_memory_bytes();
        let retained = controls.current_query_memory_bytes();
        let text = translated.expect("old/new overlap fits seven bytes");
        let observed = text.as_str().to_owned();
        drop(text);

        // Assert
        assert_eq!(observed, "abc!");
        assert_eq!(peak, 7);
        assert_eq!(retained, 4);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_reject_pattern_growth_before_reallocation() {
        // Arrange
        let limits = cassie_runtime::controls::ExecutionSettings {
            query_memory_budget_bytes: 3,
            ..cassie_runtime::controls::ExecutionSettings::default()
        };
        let controls = QueryExecutionControls::from_limits(limits, std::time::Instant::now());

        // Act
        let result = PatternText::build(3, Some(&controls), |writer| writer.push_str("four"));

        // Assert
        assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
        assert_eq!(controls.peak_query_memory_bytes(), 3);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
