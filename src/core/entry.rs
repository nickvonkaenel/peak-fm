use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

static ENTRY_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(u64, Option<FileIdentity>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    created: Option<SystemTime>,
}

impl FileIdentity {
    pub fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                device: meta.dev(),
                inode: meta.ino(),
                created: meta.created().ok(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                created: Some(meta.created().ok()?),
            })
        }
    }
}

impl EntryId {
    pub fn new() -> Self {
        Self(ENTRY_ID_COUNTER.fetch_add(1, Ordering::Relaxed), None)
    }

    pub fn scanned(metadata: &std::fs::Metadata) -> Self {
        Self(Self::new().0, FileIdentity::from_metadata(metadata))
    }

    pub fn identity(self) -> Option<FileIdentity> {
        self.1
    }
}

impl Default for EntryId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: EntryId,
    pub name: String,
    pub native_name: Option<std::ffi::OsString>,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub mode: Option<u32>, // File permissions/mode
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Directory)
    }
}
