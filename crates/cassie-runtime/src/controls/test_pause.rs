//! Request-scoped synchronization points used by cancellation and deadline tests.
//!
//! A pause is attached to one request's cancellation handle, so unrelated
//! requests never observe it.

pub mod aggregate;
pub mod copy;
pub mod regex;
pub mod scoring;
pub mod sleep;

/// The single operator-boundary pause a request handle may carry.
#[derive(Debug)]
pub enum QueryTestPause {
    Sleep(sleep::QuerySleepTestPause),
    Regex(regex::QueryRegexTestPause),
    Scoring(scoring::ScoringTestPause),
    Copy(std::sync::Arc<copy::CopyTestPause>),
}
