//! Allocates data paths inside a process-owned test fixture directory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const FIXTURE_NAMESPACE: &str = "cassie-e2e-fixtures-v1";
const OWNER_MARKER: &str = ".cassie-e2e-owner";
const RUN_PREFIX: &str = "cassie-run-";
const STALE_AFTER: Duration = Duration::from_hours(6);

/// An isolated test-owned directory removed after its storage handles close.
pub struct IsolatedDataDir(PathBuf);

impl IsolatedDataDir {
    /// # Panics
    ///
    /// Panics if the fixture namespace or ownership marker cannot be created.
    #[must_use]
    pub fn new(label: &str) -> Self {
        Self(data_path(label))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for IsolatedDataDir {
    fn drop(&mut self) {
        if !std::thread::panicking() && self.0.exists() {
            fs::remove_dir_all(&self.0).expect("remove isolated test data directory");
        }
    }
}

/// Returns a fresh path without creating a Midge store at that path.
///
/// # Panics
///
/// Panics if the fixture namespace or ownership marker cannot be created.
#[must_use]
pub fn data_path(label: &str) -> PathBuf {
    static RUN: OnceLock<FixtureRun> = OnceLock::new();
    let run = RUN.get_or_init(|| {
        let namespace =
            create_fixture_namespace(&std::env::temp_dir()).expect("create e2e fixture namespace");
        sweep_stale(&namespace, SystemTime::now());
        FixtureRun::create(&namespace).expect("create owned e2e fixture run")
    });
    run.path.join(format!("cassie-{label}-{}", Uuid::new_v4()))
}

fn create_fixture_namespace(temp: &Path) -> io::Result<PathBuf> {
    #[cfg(unix)]
    let uid = rustix::process::geteuid().as_raw();
    #[cfg(unix)]
    let namespace = unix_fixture_namespace(temp, uid);
    #[cfg(not(unix))]
    let namespace = temp.join(FIXTURE_NAMESPACE);

    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(&namespace)?;

    let metadata = fs::symlink_metadata(&namespace)?;
    if !metadata.is_dir() {
        return Err(io::Error::other(
            "e2e fixture namespace must be a directory",
        ));
    }
    #[cfg(unix)]
    if metadata.uid() != uid {
        return Err(io::Error::other(
            "e2e fixture namespace has a different owner",
        ));
    }
    Ok(namespace)
}

#[cfg(unix)]
fn unix_fixture_namespace(temp: &Path, uid: u32) -> PathBuf {
    temp.join(format!("{FIXTURE_NAMESPACE}-uid-{uid}"))
}

struct FixtureRun {
    path: PathBuf,
    owner: File,
}

impl FixtureRun {
    fn create(namespace: &Path) -> io::Result<Self> {
        let id = Uuid::new_v4().to_string();
        let path = namespace.join(format!("{RUN_PREFIX}{id}"));
        fs::create_dir(&path)?;

        let mut owner = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path.join(OWNER_MARKER))?;
        owner.try_lock()?;
        owner.write_all(id.as_bytes())?;
        Ok(Self { path, owner })
    }
}

impl Drop for FixtureRun {
    fn drop(&mut self) {
        // A child spawned in parallel can inherit this descriptor until exec.
        // End ownership even if a duplicate is still open.
        let _ = self.owner.unlock();
    }
}

fn sweep_stale(namespace: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(namespace) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_prefix(RUN_PREFIX)) else {
            continue;
        };
        if Uuid::parse_str(id).is_err() || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        if let Some(_owner) = lock_stale_owner(&path, id, now) {
            // Hold the sweep lock until after the filesystem operation, including
            // when another test process is sweeping the same namespace.
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn lock_stale_owner(path: &Path, id: &str, now: SystemTime) -> Option<File> {
    let marker = path.join(OWNER_MARKER);
    let metadata = fs::symlink_metadata(&marker).ok()?;
    if !metadata.is_file()
        || !now
            .duration_since(metadata.modified().ok()?)
            .is_ok_and(|age| age >= STALE_AFTER)
    {
        return None;
    }
    let mut owner = OpenOptions::new()
        .read(true)
        .write(true)
        .open(marker)
        .ok()?;
    owner.try_lock().ok()?;
    let mut recorded = String::new();
    // Canonical UUID strings occupy 36 bytes. Read one extra byte to reject
    // markers with trailing content.
    Read::by_ref(&mut owner)
        .take(37)
        .read_to_string(&mut recorded)
        .ok()?;
    (recorded == id).then_some(owner)
}

#[cfg(test)]
mod tests {
    use super::{sweep_stale, FixtureRun, IsolatedDataDir, OWNER_MARKER, RUN_PREFIX, STALE_AFTER};
    use std::fs::{self, FileTimes};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    fn observe_sweep(namespace: &Path, now: SystemTime, _watched: &Path) -> impl std::fmt::Debug {
        sweep_stale(namespace, now);
        "watched run not observed"
    }

    #[cfg(unix)]
    #[test]
    fn should_separate_fixture_namespaces_for_users_sharing_a_temp_directory() {
        // Arrange
        let temp = std::path::Path::new("/tmp");

        // Act
        let first = super::unix_fixture_namespace(temp, 501);
        let second = super::unix_fixture_namespace(temp, 502);

        // Assert
        assert_ne!(first, second);
        assert_eq!(first.parent(), Some(temp));
        assert_eq!(second.parent(), Some(temp));
    }

    /// Refs #2688
    #[cfg(unix)]
    #[test]
    fn should_sweep_an_abandoned_run_with_a_duplicated_owner_handle() {
        // Arrange
        let namespace = IsolatedDataDir::new("sweep-duplicated-owner");
        fs::create_dir(namespace.path()).expect("create sweep namespace");
        let run = FixtureRun::create(namespace.path()).expect("owned run");
        let now = SystemTime::now();
        let old = now - STALE_AFTER - Duration::from_mins(1);
        run.owner
            .set_times(FileTimes::new().set_modified(old))
            .expect("age owner marker");
        let duplicate = run.owner.try_clone().expect("duplicate owner handle");
        let path = run.path.clone();
        let contender = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.join(OWNER_MARKER))
            .expect("open independent marker handle");

        // Act
        let live_lock = contender.try_lock();
        sweep_stale(namespace.path(), now);
        let kept_while_owned = path.is_dir();
        drop(run);
        sweep_stale(namespace.path(), now);

        // Assert
        assert!(matches!(live_lock, Err(fs::TryLockError::WouldBlock)));
        assert!(kept_while_owned, "keep the aged run while its owner lives");
        assert!(
            !path.try_exists().expect("inspect abandoned run"),
            "collect the abandoned run with a duplicate still open; marker lock: {:?}",
            contender.try_lock()
        );
        drop(duplicate);
    }

    /// Refs #2688
    #[test]
    fn should_report_the_marker_content_guard_from_the_sweep() {
        // Arrange
        let namespace = IsolatedDataDir::new("sweep-marker-content");
        fs::create_dir(namespace.path()).expect("create sweep namespace");
        let run = FixtureRun::create(namespace.path()).expect("owned run");
        let path = run.path.clone();
        let marker = path.join(OWNER_MARKER);
        fs::write(&marker, b"invalid owner").expect("replace marker contents");
        let now = SystemTime::now();
        run.owner
            .set_times(FileTimes::new().set_modified(now - STALE_AFTER - Duration::from_mins(1)))
            .expect("age owner marker");
        drop(run);

        // Act
        let observation = observe_sweep(namespace.path(), now, &path);

        // Assert
        assert!(
            path.is_dir(),
            "preserve the directory with a mismatched marker"
        );
        assert!(
            format!("{observation:?}").contains("MarkerContentsMismatch"),
            "sweep must report the original marker content guard: {observation:?}"
        );
    }

    #[test]
    fn should_sweep_only_stale_owned_runs_without_a_live_lock() {
        // Arrange
        let namespace = IsolatedDataDir::new("sweep-namespace");
        fs::create_dir(namespace.path()).expect("create sweep namespace");
        let stale = FixtureRun::create(namespace.path()).expect("stale run");
        let fresh = FixtureRun::create(namespace.path()).expect("fresh run");
        let active = FixtureRun::create(namespace.path()).expect("active run");
        let unowned = namespace
            .path()
            .join(format!("{RUN_PREFIX}{}", uuid::Uuid::new_v4()));
        fs::create_dir(&unowned).expect("unowned directory");
        fs::write(unowned.join("data"), b"keep user data").expect("unowned data");
        let now = SystemTime::now();
        let old = now - STALE_AFTER - Duration::from_mins(1);
        let old_times = FileTimes::new().set_modified(old);
        for run in [&stale, &active] {
            fs::OpenOptions::new()
                .write(true)
                .open(run.path.join(OWNER_MARKER))
                .expect("open owner marker")
                .set_times(old_times)
                .expect("age owner marker");
        }
        fs::File::open(&unowned)
            .expect("open unowned directory")
            .set_times(old_times)
            .expect("age unowned directory");
        let stale_path = stale.path.clone();
        let fresh_path = fresh.path.clone();
        drop(stale);
        drop(fresh);

        // Act
        sweep_stale(namespace.path(), now);

        // Assert
        assert!(!stale_path.exists(), "collect the old abandoned run");
        assert!(fresh_path.is_dir(), "keep the recent abandoned run");
        assert!(
            active.path.is_dir(),
            "keep the old run that still holds its lock"
        );
        assert_eq!(
            fs::read(unowned.join("data")).expect("unowned data"),
            b"keep user data"
        );
    }
}
