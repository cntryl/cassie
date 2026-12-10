use std::path::{Path, PathBuf};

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
        self.real.persistent_handle_capability()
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
        if opts.mode == OpenMode::ReadWrite
            && opts.create_new
            && relative.starts_with("txn/ordered-scratch")
            && relative.components().count() == 4
            && relative
                .extension()
                .is_some_and(|extension| extension == "run")
        {
            return Ok(Box::new(HeldRun {
                file,
                path: self.host_path(relative),
                io: self.io.clone(),
            }));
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
}

impl ReadFile for HeldRun<'_> {
    fn read_at(&self, offset: u64, len: u64) -> FsResult<bytes::Bytes> {
        self.file.read_at(offset, len)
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
        self.file.write_at(offset, data)?;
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
