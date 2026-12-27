//! Transparent huge pages in small containers (#1652).

use std::ffi::OsString;

use super::ServerResourceProfile;

/// Up to this limit, whole 2 MiB pages behind sparsely used allocator memory
/// cost more than their faster address translation gains.
const CONSTRAINED_MEMORY_LIMIT: usize = 1024 * 1024 * 1024;
/// The option of the allocator; an operator who sets it decides.
const OPERATOR_VARIABLE: &str = "MIMALLOC_ALLOW_THP";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HugePageOutcome {
    Ineligible,
    OperatorOverride,
    Disabled,
    Rejected,
}

#[cfg(target_os = "linux")]
impl HugePageOutcome {
    pub(super) fn apply(profile: &ServerResourceProfile) -> Self {
        apply_policy(
            profile,
            |name| std::env::var_os(name),
            || {
                let (on, unused): (libc::c_ulong, libc::c_ulong) = (1, 0);
                // SAFETY: This option takes integers only and changes how the
                // kernel backs later page faults of this process.
                unsafe { libc::prctl(libc::PR_SET_THP_DISABLE, on, unused, unused, unused) == 0 }
            },
        )
    }

    pub(crate) fn log(self) {
        match self {
            Self::Ineligible => {}
            Self::OperatorOverride => tracing::info!(
                huge_page_policy = "operator_override",
                "Kept the explicit transparent huge page setting"
            ),
            Self::Disabled => tracing::info!(
                huge_page_policy = "disabled",
                "Disabled transparent huge pages for the small memory limit"
            ),
            Self::Rejected => tracing::warn!(
                huge_page_policy = "request_rejected",
                "The kernel refused to disable transparent huge pages"
            ),
        }
    }
}

fn apply_policy(
    profile: &ServerResourceProfile,
    read_env: impl Fn(&str) -> Option<OsString>,
    disable: impl FnOnce() -> bool,
) -> HugePageOutcome {
    if !profile
        .memory_limit
        .is_some_and(|bytes| (1..=CONSTRAINED_MEMORY_LIMIT).contains(&bytes))
    {
        return HugePageOutcome::Ineligible;
    }
    if read_env(OPERATOR_VARIABLE).is_some() {
        return HugePageOutcome::OperatorOverride;
    }
    if disable() {
        HugePageOutcome::Disabled
    } else {
        HugePageOutcome::Rejected
    }
}

#[cfg(test)]
mod tests {
    use super::{apply_policy, HugePageOutcome, CONSTRAINED_MEMORY_LIMIT};
    use crate::server_resources::ServerResourceProfile;

    fn profile(memory_limit: Option<usize>) -> ServerResourceProfile {
        ServerResourceProfile {
            memory_limit,
            parallelism: None,
            cloud_storage: false,
        }
    }

    /// Refs #1652.
    #[test]
    fn should_disable_huge_pages_only_up_to_the_constrained_memory_limit() {
        // Arrange
        let limits = [
            Some(CONSTRAINED_MEMORY_LIMIT / 2),
            Some(CONSTRAINED_MEMORY_LIMIT),
            Some(CONSTRAINED_MEMORY_LIMIT + 1),
            None,
        ];

        // Act
        let outcomes = limits.map(|limit| apply_policy(&profile(limit), |_| None, || true));

        // Assert
        assert_eq!(
            outcomes,
            [
                HugePageOutcome::Disabled,
                HugePageOutcome::Disabled,
                HugePageOutcome::Ineligible,
                HugePageOutcome::Ineligible,
            ]
        );
    }

    /// Refs #1652.
    #[test]
    fn should_keep_the_huge_page_setting_of_the_operator() {
        // Arrange
        let constrained = profile(Some(CONSTRAINED_MEMORY_LIMIT));

        // Act
        let outcome = apply_policy(
            &constrained,
            |name| (name == "MIMALLOC_ALLOW_THP").then(|| "1".into()),
            || unreachable!("the operator decides"),
        );

        // Assert
        assert_eq!(outcome, HugePageOutcome::OperatorOverride);
    }

    /// Refs #1652.
    #[test]
    fn should_report_a_kernel_that_refuses_the_huge_page_request() {
        // Arrange
        let constrained = profile(Some(CONSTRAINED_MEMORY_LIMIT));

        // Act
        let outcome = apply_policy(&constrained, |_| None, || false);

        // Assert
        assert_eq!(outcome, HugePageOutcome::Rejected);
    }
}
