use std::ffi::OsString;
use std::num::NonZeroUsize;

use super::allocator::{apply_policy, ArenaOutcome};
use super::ServerResourceProfile;

const MAX_MEMORY: usize = 512 * 1024 * 1024;

fn profile(
    memory_limit: Option<usize>,
    cpus: Option<usize>,
    cloud_storage: bool,
) -> ServerResourceProfile {
    ServerResourceProfile {
        memory_limit,
        parallelism: cpus.and_then(NonZeroUsize::new),
        cloud_storage,
    }
}

#[test]
fn should_request_two_arenas_for_the_constrained_cloud_profile() {
    // Arrange
    let mut requests = Vec::new();

    // Act
    let outcomes = [MAX_MEMORY - 1, MAX_MEMORY].map(|memory| {
        apply_policy(
            &profile(Some(memory), Some(1), true),
            |_| None,
            |limit| {
                requests.push(limit);
                true
            },
        )
    });

    // Assert
    assert_eq!(outcomes, [ArenaOutcome::Accepted; 2]);
    assert_eq!(requests, [2, 2]);
}

#[test]
fn should_skip_the_allocator_default_for_other_profiles() {
    // Arrange
    let profiles = [
        profile(Some(MAX_MEMORY), Some(1), false),
        profile(Some(MAX_MEMORY), Some(2), true),
        profile(Some(MAX_MEMORY), None, true),
        profile(Some(MAX_MEMORY + 1), Some(1), true),
        profile(Some(0), Some(1), true),
        profile(None, Some(1), true),
    ];
    let mut requests = 0;

    // Act
    let outcomes = profiles.map(|profile| {
        apply_policy(
            &profile,
            |_| None,
            |_| {
                requests += 1;
                true
            },
        )
    });

    // Assert
    assert_eq!(outcomes, [ArenaOutcome::Ineligible; 6]);
    assert_eq!(requests, 0);
}

#[test]
fn should_preserve_an_explicit_allocator_policy() {
    // Arrange
    let profile = profile(Some(MAX_MEMORY), Some(1), true);
    let settings = [
        ("MALLOC_ARENA_MAX", "0"),
        ("MALLOC_ARENA_MAX", ""),
        ("MALLOC_ARENA_TEST", "4"),
        ("MALLOC_ARENA_TEST", "invalid"),
        (
            "GLIBC_TUNABLES",
            "glibc.malloc.tcache_count=0:glibc.malloc.arena_max=:other=7",
        ),
        ("GLIBC_TUNABLES", ":glibc.malloc.arena_test=invalid=value::"),
    ];
    let mut requests = 0;

    // Act
    let outcomes = settings.map(|(name, value)| {
        apply_policy(
            &profile,
            |key| (key == name).then(|| OsString::from(value)),
            |_| {
                requests += 1;
                true
            },
        )
    });

    // Assert
    assert_eq!(outcomes, [ArenaOutcome::OperatorOverride; 6]);
    assert_eq!(requests, 0);
}

#[test]
fn should_match_only_exact_allocator_tunable_assignments() {
    // Arrange
    let profile = profile(Some(MAX_MEMORY), Some(1), true);
    let tunables = concat!(
        "glibc.malloc.tcache_count=0:",
        "glibc.malloc.arena_maximum=4:",
        "prefix.glibc.malloc.arena_test=4:",
        "glibc.malloc.arena_max:",
        "other=glibc.malloc.arena_test=4",
    );
    let mut requested = None;

    // Act
    let outcome = apply_policy(
        &profile,
        |key| (key == "GLIBC_TUNABLES").then(|| OsString::from(tunables)),
        |limit| {
            requested = Some(limit);
            true
        },
    );

    // Assert
    assert_eq!(outcome, ArenaOutcome::Accepted);
    assert_eq!(requested, Some(2));
}

#[cfg(unix)]
#[test]
fn should_recognize_an_allocator_override_in_non_utf8_tunables() {
    use std::os::unix::ffi::OsStringExt;

    // Arrange
    let profile = profile(Some(MAX_MEMORY), Some(1), true);
    let tunables = OsString::from_vec(b"other=\xFF:glibc.malloc.arena_max=\xFE".to_vec());
    let mut requested = None;

    // Act
    let outcome = apply_policy(
        &profile,
        |key| (key == "GLIBC_TUNABLES").then(|| tunables.clone()),
        |limit| {
            requested = Some(limit);
            true
        },
    );

    // Assert
    assert_eq!(outcome, ArenaOutcome::OperatorOverride);
    assert_eq!(requested, None);
}

#[test]
fn should_report_a_rejected_arena_request() {
    // Arrange
    let profile = profile(Some(MAX_MEMORY), Some(1), true);
    let mut requests = 0;

    // Act
    let outcome = apply_policy(
        &profile,
        |_| None,
        |_| {
            requests += 1;
            false
        },
    );

    // Assert
    assert_eq!(outcome, ArenaOutcome::Rejected);
    assert_eq!(requests, 1);
}
