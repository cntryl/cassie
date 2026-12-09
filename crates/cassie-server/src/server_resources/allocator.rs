use std::ffi::{c_int, OsString};

use super::ServerResourceProfile;

const CONSTRAINED_MEMORY_LIMIT: usize = 512 * 1024 * 1024;
const ARENA_MAX: c_int = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArenaOutcome {
    Ineligible,
    OperatorOverride,
    Accepted,
    Rejected,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
impl ArenaOutcome {
    pub(super) fn apply(profile: &ServerResourceProfile) -> Self {
        apply_policy(
            profile,
            |name| std::env::var_os(name),
            |limit| {
                // SAFETY: This glibc option takes an integer arena count with no
                // pointer arguments. The server calls it before starting workers.
                unsafe { libc::mallopt(libc::M_ARENA_MAX, limit) != 0 }
            },
        )
    }

    pub(crate) fn log(self) {
        match self {
            Self::Ineligible => {}
            Self::OperatorOverride => tracing::info!(
                allocator_arena_policy = "operator_override",
                "Kept explicit GNU allocator arena policy"
            ),
            Self::Accepted => tracing::info!(
                allocator_arena_policy = "request_accepted",
                requested_arena_max = ARENA_MAX,
                "GNU allocator accepted the startup arena request"
            ),
            Self::Rejected => tracing::warn!(
                allocator_arena_policy = "request_rejected",
                requested_arena_max = ARENA_MAX,
                "GNU allocator rejected the startup arena request"
            ),
        }
    }
}

pub(super) fn apply_policy(
    profile: &ServerResourceProfile,
    read_env: impl Fn(&str) -> Option<OsString>,
    set_arena_limit: impl FnOnce(c_int) -> bool,
) -> ArenaOutcome {
    if !profile.cloud_storage
        || !profile.parallelism.is_some_and(|cpus| cpus.get() == 1)
        || !profile
            .memory_limit
            .is_some_and(|bytes| (1..=CONSTRAINED_MEMORY_LIMIT).contains(&bytes))
    {
        return ArenaOutcome::Ineligible;
    }

    if read_env("MALLOC_ARENA_MAX").is_some()
        || read_env("MALLOC_ARENA_TEST").is_some()
        || read_env("GLIBC_TUNABLES")
            .is_some_and(|tunables| has_arena_tunable(tunables.as_encoded_bytes()))
    {
        return ArenaOutcome::OperatorOverride;
    }

    if set_arena_limit(ARENA_MAX) {
        ArenaOutcome::Accepted
    } else {
        ArenaOutcome::Rejected
    }
}

fn has_arena_tunable(tunables: &[u8]) -> bool {
    tunables.split(|&byte| byte == b':').any(|segment| {
        let mut fields = segment.splitn(2, |&byte| byte == b'=');
        fields.next().is_some_and(|key| {
            key == b"glibc.malloc.arena_max" || key == b"glibc.malloc.arena_test"
        }) && fields.next().is_some()
    })
}
