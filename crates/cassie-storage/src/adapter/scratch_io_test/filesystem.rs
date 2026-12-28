use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cntryl_midge::__internal::io::{
    DirEntry, Durability, File, Fs, FsPath, FsResult, HostAddressing, Metadata, OpenMode,
    OpenOptions, PersistentHandleFs, ReadFile, ReadFs, RealFs,
};
use cntryl_midge_core::io::FsLock;

use super::ScratchIo;

pub(super) struct HeldScratchFs {
    real: RealFs,
    io: ScratchIo,
}

impl HeldScratchFs {
    pub(super) fn new(root: &Path, io: ScratchIo) -> FsResult<Self> {
        Ok(Self {
            real: RealFs::new(root)?,
            io,
        })
    }

    fn host_path(&self, relative: &Path) -> PathBuf {
        self.real
            .host_addressing()
            .expect("real local root")
            .named_root
            .join(relative)
    }
}

fn is_run(relative: &Path) -> bool {
    relative.starts_with("txn/ordered-scratch")
        && relative.components().count() == 4
        && relative
            .extension()
            .is_some_and(|extension| extension == "run")
}

impl PersistentHandleFs for HeldScratchFs {
    fn open_persistent(&self, path: &FsPath, opts: OpenOptions) -> FsResult<Box<dyn File>> {
        let file = self
            .real
            .persistent_handle_capability()
            .expect("real local persistent handles")
            .open_persistent(path, opts)?;
        let relative = Path::new(&path.0);
        if opts.mode == OpenMode::ReadOnly && is_run(relative) {
            return Ok(Box::new(HeldRun::new(
                file,
                self.host_path(relative),
                &self.io,
            )));
        }
        Ok(file)
    }
}

impl ReadFs for HeldScratchFs {
    fn open_read(&self, path: &FsPath) -> FsResult<Box<dyn ReadFile + '_>> {
        self.real.open_read(path)
    }

    fn exists(&self, path: &FsPath) -> FsResult<bool> {
        self.real.exists(path)
    }

    fn metadata(&self, path: &FsPath) -> FsResult<Metadata> {
        self.real.metadata(path)
    }

    fn list_dir(&self, path: &FsPath) -> FsResult<Vec<DirEntry>> {
        self.real.list_dir(path)
    }
}

impl Fs for HeldScratchFs {
    fn persistent_handle_capability(&self) -> Option<&dyn PersistentHandleFs> {
        self.real
            .persistent_handle_capability()
            .map(|_| self as &dyn PersistentHandleFs)
    }

    fn host_addressing(&self) -> Option<HostAddressing<'_>> {
        self.real.host_addressing()
    }

    fn coordination_key(&self) -> u64 {
        self.real.coordination_key()
    }

    fn try_lock_exclusive(&self, path: &FsPath) -> FsResult<Box<dyn FsLock>> {
        self.real.try_lock_exclusive(path)
    }

    fn open(&self, path: &FsPath, opts: OpenOptions) -> FsResult<Box<dyn File + '_>> {
        let file = self.real.open(path, opts)?;
        let relative = Path::new(&path.0);
        if opts.mode == OpenMode::ReadWrite && opts.create_new && is_run(relative) {
            return Ok(Box::new(HeldRun::new(
                file,
                self.host_path(relative),
                &self.io,
            )));
        }
        Ok(file)
    }

    fn remove_file(&self, path: &FsPath) -> FsResult<()> {
        self.real.remove_file(path)
    }

    fn create_dir_all(&self, path: &FsPath) -> FsResult<()> {
        self.real.create_dir_all(path)
    }

    fn remove_dir_all(&self, path: &FsPath) -> FsResult<()> {
        let relative = Path::new(&path.0);
        if relative.starts_with("txn/ordered-scratch") && relative.components().count() == 3 {
            let directory = self.host_path(relative);
            self.io.hold_unlink(&directory);
        }
        self.real.remove_dir_all(path)
    }

    fn sync_dir(&self, path: &FsPath, durability: Durability) -> FsResult<()> {
        self.real.sync_dir(path, durability)
    }

    fn publish_immutable_if_absent(&self, from: &FsPath, to: &FsPath) -> FsResult<()> {
        self.real.publish_immutable_if_absent(from, to)
    }

    fn rename_atomic(&self, from: &FsPath, to: &FsPath) -> FsResult<()> {
        self.real.rename_atomic(from, to)
    }
}

struct HeldRun<'a> {
    file: Box<dyn File + 'a>,
    path: PathBuf,
    io: ScratchIo,
    next_offset: AtomicU64,
}

impl<'a> HeldRun<'a> {
    fn new(file: Box<dyn File + 'a>, path: PathBuf, io: &ScratchIo) -> Self {
        Self {
            file,
            path,
            io: io.clone(),
            next_offset: AtomicU64::new(0),
        }
    }

    fn record(&self, offset: u64, bytes: usize, write: bool) {
        let bytes = u64::try_from(bytes).expect("scratch size fits the native offset");
        let mut state = self.io.0.lock().unwrap();
        let counts = &mut state.counts;
        let next = offset.checked_add(bytes).expect("published scratch offset");
        if self.next_offset.swap(next, Ordering::Relaxed) != offset {
            counts.nonsequential += 1;
        }
        if write {
            counts.writes += 1;
            counts.written_bytes += bytes;
        } else {
            counts.reads += 1;
            counts.read_bytes += bytes;
        }
    }
}

impl ReadFile for HeldRun<'_> {
    fn read_at(&self, offset: u64, len: u64) -> FsResult<bytes::Bytes> {
        let data = self.file.read_at(offset, len)?;
        self.record(offset, data.len(), false);
        Ok(data)
    }

    fn len(&self) -> FsResult<u64> {
        self.file.len()
    }

    fn has_read_ahead(&self) -> bool {
        self.file.has_read_ahead()
    }
}

impl File for HeldRun<'_> {
    fn write_at(&mut self, offset: u64, data: bytes::Bytes) -> FsResult<()> {
        let bytes = data.len();
        self.file.write_at(offset, data)?;
        self.record(offset, bytes, true);
        self.io.hold_write(&self.path);
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> FsResult<()> {
        self.file.truncate(len)
    }

    fn append(&mut self, data: bytes::Bytes) -> FsResult<u64> {
        self.file.append(data)
    }

    fn sync(&mut self, durability: Durability) -> FsResult<()> {
        self.file.sync(durability)
    }
}
