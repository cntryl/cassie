//! One private match/capture interface for native regular and owned constraint paths.

use super::{bounded, constraints, CassieError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use regex_automata::{util::captures::Captures as NativeCaptures, Input, Match, Span};

pub enum Regex {
    Native(NativeRegex),
    Constraint(constraints::Regex),
}

pub struct NativeRegex {
    regex: Box<bounded::Regex>,
    _allocation: Option<QueryMemoryReservation>,
}

impl NativeRegex {
    pub(super) fn program(&self) -> &std::sync::Arc<bounded::Program> {
        self.regex.program()
    }

    pub fn new(
        regex: bounded::Regex,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        let allocation = controls
            .map(|controls| controls.reserve_query_memory(std::mem::size_of::<bounded::Regex>()))
            .transpose()?;
        Ok(Self {
            regex: Box::new(regex),
            _allocation: allocation,
        })
    }
}

pub enum Captures {
    Native(NativeCaptures),
    Constraint(constraints::Captures),
}

impl Regex {
    pub fn is_match(
        &self,
        input: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<bool, CassieError> {
        match self {
            Self::Native(regex) => Ok(regex.regex.is_match(input)),
            Self::Constraint(regex) => regex
                .find(&Input::new(input), controls)
                .map(|matched| matched.is_some()),
        }
    }

    pub fn find(
        &self,
        input: Input<'_>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Option<Match>, CassieError> {
        match self {
            Self::Native(regex) => Ok(regex.regex.find(input)),
            Self::Constraint(regex) => regex.find(&input, controls),
        }
    }

    pub fn create_captures(
        &self,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Captures, CassieError> {
        match self {
            Self::Native(regex) => Ok(Captures::Native(regex.regex.create_captures())),
            Self::Constraint(regex) => regex.create_captures(controls).map(Captures::Constraint),
        }
    }

    /// The number of parenthesized subexpressions.
    pub fn capture_groups(&self) -> usize {
        match self {
            Self::Native(regex) => regex.regex.capture_groups(),
            Self::Constraint(regex) => regex.capture_groups(),
        }
    }

    pub fn search_captures(
        &self,
        input: &Input<'_>,
        captures: &mut Captures,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        match (self, captures) {
            (Self::Native(regex), Captures::Native(captures)) => {
                regex.regex.search_captures(input, captures);
                Ok(())
            }
            (Self::Constraint(regex), Captures::Constraint(captures)) => {
                regex.search_captures(input, captures, controls)
            }
            _ => unreachable!("captures are created by their matching private regex"),
        }
    }
}

impl Captures {
    pub fn get_match(&self) -> Option<Match> {
        match self {
            Self::Native(captures) => captures.get_match(),
            Self::Constraint(captures) => captures.get_match(),
        }
    }

    pub fn get_group(&self, group: usize) -> Option<Span> {
        match self {
            Self::Native(captures) => captures.get_group(group),
            Self::Constraint(captures) => captures.get_group(group),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{bounded, NativeRegex};
    use cassie_runtime::controls::QueryExecutionControls;

    #[test]
    fn should_admit_native_regex_box_at_its_allocation_boundary() {
        // Arrange
        let bytes = std::mem::size_of::<bounded::Regex>();
        let controls = |budget| {
            QueryExecutionControls::from_limits(
                cassie_runtime::controls::ExecutionSettings {
                    query_memory_budget_bytes: budget,
                    ..cassie_runtime::controls::ExecutionSettings::default()
                },
                std::time::Instant::now(),
            )
        };
        let below = controls(bytes - 1);
        let exact = controls(bytes);
        let fixture = || {
            bounded::Regex::build("x", regex_automata::util::syntax::Config::new(), None, None)
                .expect("native regex fixture")
        };

        // Act
        let rejected = NativeRegex::new(fixture(), Some(&below));
        let admitted = NativeRegex::new(fixture(), Some(&exact)).expect("exact admission");
        let retained = exact.current_query_memory_bytes();
        drop(admitted);

        // Assert
        assert!(rejected.is_err());
        assert_eq!(below.current_query_memory_bytes(), 0);
        assert_eq!(retained, bytes);
        assert_eq!(exact.current_query_memory_bytes(), 0);
    }
}
