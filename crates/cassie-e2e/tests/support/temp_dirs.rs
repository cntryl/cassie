//! Allocates data paths inside a process-owned test fixture directory.

use std::fmt;
use std::fs::{self, DirEntry, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, SystemTimeError};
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
    sweep_stale_with(namespace, now, |_, _| {});
}

enum SweepSkip {
    Io(&'static str, io::Error),
    NotDirectory,
    MarkerNotFile,
    MarkerFromFuture(SystemTimeError),
    MarkerTooRecent(Duration),
    MarkerLock(TryLockError),
    MarkerContentsMismatch,
}

impl fmt::Debug for SweepSkip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(step, error) => f.debug_tuple(step).field(error).finish(),
            Self::NotDirectory => f.write_str("NotDirectory"),
            Self::MarkerNotFile => f.write_str("MarkerNotFile"),
            Self::MarkerFromFuture(error) => {
                f.debug_tuple("MarkerFromFuture").field(error).finish()
            }
            Self::MarkerTooRecent(age) => f.debug_tuple("MarkerTooRecent").field(age).finish(),
            Self::MarkerLock(error) => f.debug_tuple("MarkerLock").field(error).finish(),
            Self::MarkerContentsMismatch => f.write_str("MarkerContentsMismatch"),
        }
    }
}

fn sweep_stale_with(
    namespace: &Path,
    now: SystemTime,
    mut observe: impl FnMut(Option<&Path>, Result<(), SweepSkip>),
) {
    let entries = match fs::read_dir(namespace) {
        Ok(entries) => entries,
        Err(error) => {
            observe(None, Err(SweepSkip::Io("OpenNamespace", error)));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                observe(None, Err(SweepSkip::Io("ReadEntry", error)));
                continue;
            }
        };
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_prefix(RUN_PREFIX)) else {
            continue;
        };
        if Uuid::parse_str(id).is_err() {
            continue;
        }
        let path = entry.path();
        observe(Some(&path), sweep_stale_run(&entry, &path, id, now));
    }
}

fn sweep_stale_run(
    entry: &DirEntry,
    path: &Path,
    id: &str,
    now: SystemTime,
) -> Result<(), SweepSkip> {
    let kind = entry
        .file_type()
        .map_err(|error| SweepSkip::Io("EntryFileType", error))?;
    if !kind.is_dir() {
        return Err(SweepSkip::NotDirectory);
    }
    // Hold the sweep lock until after the filesystem operation, including
    // when another test process is sweeping the same namespace.
    let _owner = lock_stale_owner(path, id, now)?;
    fs::remove_dir_all(path).map_err(|error| SweepSkip::Io("RemoveDirectory", error))
}

fn lock_stale_owner(path: &Path, id: &str, now: SystemTime) -> Result<File, SweepSkip> {
    let marker = path.join(OWNER_MARKER);
    let metadata =
        fs::symlink_metadata(&marker).map_err(|error| SweepSkip::Io("MarkerMetadata", error))?;
    if !metadata.is_file() {
        return Err(SweepSkip::MarkerNotFile);
    }
    let modified = metadata
        .modified()
        .map_err(|error| SweepSkip::Io("MarkerModifiedTime", error))?;
    let age = now
        .duration_since(modified)
        .map_err(SweepSkip::MarkerFromFuture)?;
    if age < STALE_AFTER {
        return Err(SweepSkip::MarkerTooRecent(age));
    }
    let mut owner = OpenOptions::new()
        .read(true)
        .write(true)
        .open(marker)
        .map_err(|error| SweepSkip::Io("OpenMarker", error))?;
    owner.try_lock().map_err(SweepSkip::MarkerLock)?;
    let mut recorded = String::new();
    // Canonical UUID strings occupy 36 bytes. Read one extra byte to reject
    // markers with trailing content.
    Read::by_ref(&mut owner)
        .take(37)
        .read_to_string(&mut recorded)
        .map_err(|error| SweepSkip::Io("ReadMarker", error))?;
    if recorded == id {
        Ok(owner)
    } else {
        Err(SweepSkip::MarkerContentsMismatch)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        sweep_stale, sweep_stale_with, FixtureRun, IsolatedDataDir, OWNER_MARKER, RUN_PREFIX,
        STALE_AFTER,
    };
    use std::fs::{self, FileTimes};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    #[derive(Debug, Default)]
    struct SweepObservation {
        watched_run: Vec<Result<(), super::SweepSkip>>,
        enumeration_errors: Vec<Result<(), super::SweepSkip>>,
    }

    fn observe_sweep(namespace: &Path, now: SystemTime, watched: &Path) -> SweepObservation {
        let mut observation = SweepObservation::default();
        sweep_stale_with(namespace, now, |path, outcome| match path {
            Some(path) if path == watched => observation.watched_run.push(outcome),
            None => observation.enumeration_errors.push(outcome),
            Some(_) => {}
        });
        observation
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
        run.owner.set_len(0).expect("truncate owner marker");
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
        let observation = observe_sweep(namespace.path(), now, &stale_path);

        // Assert
        let stale_exists = stale_path.try_exists().unwrap_or_else(|error| {
            panic!("inspect old abandoned run {stale_path:?}: {error}; sweep: {observation:?}");
        });
        assert!(
            !stale_exists,
            "collect the old abandoned run {stale_path:?}; sweep: {observation:?}"
        );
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
