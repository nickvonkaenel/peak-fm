#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

static ENTRY_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(u64, Option<FileIdentity>);

/// Stable identity of a filesystem object, used to detect that a path was
/// replaced by a different file between scanning and syncing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    /// NTFS file ID. Creation time alone is not enough on Windows: file-system
    /// tunneling gives a file created in place of a just-renamed one the old
    /// creation time.
    #[cfg(windows)]
    volume: u32,
    #[cfg(windows)]
    index: u64,
    #[cfg(not(windows))]
    created: Option<SystemTime>,
}

impl FileIdentity {
    #[cfg(not(windows))]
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

    /// Identity of the object at `path`, without following a final symlink.
    pub fn of_path(path: &Path) -> Option<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            };
            // Attribute-only access works for directories and read-protected files.
            let file = std::fs::OpenOptions::new()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(path)
                .ok()?;
            Self::of_file(&file)
        }
        #[cfg(not(windows))]
        {
            Self::from_metadata(&path.symlink_metadata().ok()?)
        }
    }

    /// Identity of an already opened file.
    pub fn of_file(file: &std::fs::File) -> Option<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::{
                Foundation::HANDLE,
                Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the handle is owned by `file` and stays open for the call.
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
            Some(Self {
                volume: info.dwVolumeSerialNumber,
                index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            })
        }
        #[cfg(not(windows))]
        {
            Self::from_metadata(&file.metadata().ok()?)
        }
    }
}

/// File identities for every entry of `dir`, read in batches through one
/// directory handle instead of opening each entry.
#[cfg(windows)]
pub fn dir_identities(dir: &Path) -> std::io::Result<HashMap<OsString, FileIdentity>> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::{ERROR_NO_MORE_FILES, HANDLE},
        Storage::FileSystem::{
            FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY,
        },
    };

    let handle = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(dir)?;
    let volume = FileIdentity::of_file(&handle)
        .ok_or_else(|| std::io::Error::other("could not read directory volume"))?
        .volume;
    let raw = HANDLE(handle.as_raw_handle());

    // u64 storage keeps the buffer aligned for FILE_ID_BOTH_DIR_INFO.
    let mut buffer = vec![0u64; 8 * 1024];
    let byte_len = (buffer.len() * std::mem::size_of::<u64>()) as u32;
    let mut identities = HashMap::new();
    let mut class = FileIdBothDirectoryRestartInfo;
    loop {
        // SAFETY: the buffer is writable, aligned and `byte_len` bytes long.
        let result = unsafe {
            GetFileInformationByHandleEx(raw, class, buffer.as_mut_ptr().cast(), byte_len)
        };
        if let Err(error) = result {
            if error.code() == ERROR_NO_MORE_FILES.to_hresult() {
                return Ok(identities);
            }
            return Err(std::io::Error::from_raw_os_error(error.code().0 & 0xffff));
        }
        class = FileIdBothDirectoryInfo;
        let base = buffer.as_ptr().cast::<u8>();
        let mut offset = 0usize;
        loop {
            // SAFETY: the kernel fills the buffer with a chain of records whose
            // NextEntryOffset values stay inside the bytes it wrote.
            let record = unsafe { &*base.add(offset).cast::<FILE_ID_BOTH_DIR_INFO>() };
            let name_len = record.FileNameLength as usize / 2;
            // SAFETY: FileName holds FileNameLength bytes of UTF-16 data.
            let name = unsafe { std::slice::from_raw_parts(record.FileName.as_ptr(), name_len) };
            identities.insert(
                OsString::from_wide(name),
                FileIdentity {
                    volume,
                    index: record.FileId as u64,
                },
            );
            if record.NextEntryOffset == 0 {
                break;
            }
            offset += record.NextEntryOffset as usize;
        }
    }
}

impl EntryId {
    pub fn new() -> Self {
        Self(ENTRY_ID_COUNTER.fetch_add(1, Ordering::Relaxed), None)
    }

    pub fn scanned(identity: Option<FileIdentity>) -> Self {
        Self(Self::new().0, identity)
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

#[cfg(all(test, windows))]
mod identity_tests {
    use super::*;

    #[test]
    fn batched_directory_ids_match_per_path_ids_across_buffer_refills() {
        let dir = tempfile::tempdir().unwrap();
        // Enough long names to need several 64 KiB result buffers.
        for i in 0..1500 {
            std::fs::write(dir.path().join(format!("{i:04}-{}", "x".repeat(60))), b"").unwrap();
        }
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let ids = dir_identities(dir.path()).unwrap();
        assert_eq!(ids.len(), 1501 + 2); // entries plus "." and ".."
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            assert_eq!(
                ids.get(&entry.file_name()).copied(),
                FileIdentity::of_path(&entry.path())
            );
        }
    }

    #[test]
    fn replacing_a_renamed_file_changes_identity_despite_tunneling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, b"original").unwrap();
        let before = FileIdentity::of_path(&path).unwrap();
        std::fs::rename(&path, dir.path().join("moved")).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        assert_ne!(FileIdentity::of_path(&path), Some(before));
        assert_eq!(
            FileIdentity::of_path(&dir.path().join("moved")),
            Some(before)
        );
    }
}
