use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

/// A destination name paired with the already-resolved directory that owns it.
///
/// The parent is walked one component at a time without following links.  All
/// mutations then use the retained directory handle, so replacing the pathname
/// after resolution cannot redirect the operation to another directory.
pub(super) struct Destination {
    parent: platform::Directory,
    parent_path: PathBuf,
    path: PathBuf,
    name: OsString,
}

impl Destination {
    pub(super) fn resolve(path: &Path) -> io::Result<Self> {
        let normalized: PathBuf = path.components().collect();
        let path = if normalized.is_absolute() {
            normalized
        } else {
            std::env::current_dir()?.join(normalized)
        };
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no name"))?
            .to_os_string();
        let parent_path = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?
            .to_path_buf();
        let parent = platform::Directory::open_or_create(&parent_path)?;
        Ok(Self {
            parent,
            parent_path,
            path,
            name,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn ensure_absent(&self) -> io::Result<()> {
        self.parent.ensure_absent(&self.name)
    }

    pub(super) fn create_file(&self) -> io::Result<File> {
        self.parent.create_file(&self.name)
    }

    pub(super) fn create_dir(&self) -> io::Result<Directory> {
        self.parent.create_dir(&self.name)
    }

    pub(super) fn rename_from_path(&self, source: &Path) -> io::Result<()> {
        self.parent.rename_from_path(source, &self.name)
    }

    #[cfg(not(windows))]
    pub(super) fn link_from_path(&self, source: &Path) -> io::Result<()> {
        self.parent.link_from_path(source, &self.name)
    }

    pub(super) fn rename_from_dir(
        &self,
        source: &Directory,
        source_name: &OsStr,
    ) -> io::Result<()> {
        self.parent
            .rename_from_dir(&source.inner, source_name, &self.name)
    }

    pub(super) fn staging_dir(&self, prefix: &str) -> io::Result<StagingDirectory> {
        let parent = self.parent.try_clone()?;
        let (directory, name) = self.parent.create_unique_dir(prefix)?;
        let path = self.parent_path.join(&name);
        Ok(StagingDirectory {
            parent,
            directory: Directory { inner: directory },
            name,
            path,
        })
    }
}

pub(super) struct Directory {
    inner: platform::Directory,
}

impl Directory {
    pub(super) fn create_file(&self, name: &OsStr) -> io::Result<File> {
        self.inner.create_file(name)
    }

    pub(super) fn create_dir(&self, name: &OsStr) -> io::Result<Self> {
        self.inner
            .create_dir(name)
            .map(|inner| Self { inner })
    }

    pub(super) fn create_symlink(
        &self,
        target: &Path,
        name: &OsStr,
        is_dir: bool,
    ) -> io::Result<()> {
        self.inner.create_symlink(target, name, is_dir)
    }
}

pub(super) struct StagingDirectory {
    parent: platform::Directory,
    directory: Directory,
    name: OsString,
    path: PathBuf,
}

impl StagingDirectory {
    pub(super) fn directory(&self) -> &Directory {
        &self.directory
    }

    pub(super) fn entry_path(&self) -> PathBuf {
        self.path.join("entry")
    }

    /// Remove a staging directory after its entry has been published.  A
    /// non-empty directory is deliberately preserved for recovery.
    pub(super) fn remove_if_empty(self) -> io::Result<()> {
        self.parent
            .remove_empty_child(&self.name, self.directory.inner)
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    pub(super) struct Directory {
        handle: File,
    }

    impl Directory {
        pub(super) fn open_or_create(path: &Path) -> io::Result<Self> {
            let mut current = open_root()?;
            for component in path.components() {
                match component {
                    Component::RootDir | Component::CurDir => {}
                    Component::Normal(name) => {
                        current = match current.open_dir(name) {
                            Ok(directory) => directory,
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                match current.mkdir(name, 0o777) {
                                    Ok(()) => {}
                                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                                    Err(error) => return Err(error),
                                }
                                current.open_dir(name)?
                            }
                            Err(error) => return Err(error),
                        };
                    }
                    Component::ParentDir | Component::Prefix(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "destination parent contains an invalid component",
                        ));
                    }
                }
            }
            Ok(current)
        }

        pub(super) fn try_clone(&self) -> io::Result<Self> {
            self.handle.try_clone().map(|handle| Self { handle })
        }

        fn open_dir(&self, name: &OsStr) -> io::Result<Self> {
            let name = c_name(name)?;
            // SAFETY: `name` is NUL-terminated and the retained descriptor is live.
            let descriptor = unsafe {
                libc::openat(
                    self.handle.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY
                        | libc::O_DIRECTORY
                        | libc::O_CLOEXEC
                        | libc::O_NOFOLLOW,
                    0,
                )
            };
            if descriptor < 0 {
                return Err(parent_lookup_error(io::Error::last_os_error()));
            }
            // SAFETY: `openat` returned a new owned descriptor.
            let handle = unsafe { File::from_raw_fd(descriptor) };
            Ok(Self { handle })
        }

        fn mkdir(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<()> {
            let name = c_name(name)?;
            // SAFETY: `name` is NUL-terminated and the retained descriptor is live.
            let result = unsafe { libc::mkdirat(self.handle.as_raw_fd(), name.as_ptr(), mode) };
            cvt(result)
        }

        pub(super) fn ensure_absent(&self, name: &OsStr) -> io::Result<()> {
            let name = c_name(name)?;
            let mut metadata = MaybeUninit::<libc::stat>::uninit();
            // SAFETY: the output points to writable storage and `name` is terminated.
            let result = unsafe {
                libc::fstatat(
                    self.handle.as_raw_fd(),
                    name.as_ptr(),
                    metadata.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination already exists",
                ));
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        }

        pub(super) fn create_file(&self, name: &OsStr) -> io::Result<File> {
            let name = c_name(name)?;
            // SAFETY: `name` is NUL-terminated and the retained descriptor is live.
            let descriptor = unsafe {
                libc::openat(
                    self.handle.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_CLOEXEC
                        | libc::O_NOFOLLOW,
                    0o666,
                )
            };
            if descriptor < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `openat` returned a new owned descriptor.
            Ok(unsafe { File::from_raw_fd(descriptor) })
        }

        pub(super) fn create_dir(&self, name: &OsStr) -> io::Result<Self> {
            self.mkdir(name, 0o777)?;
            self.open_dir(name)
        }

        pub(super) fn create_unique_dir(
            &self,
            prefix: &str,
        ) -> io::Result<(Self, OsString)> {
            for _ in 0..128 {
                let name = OsString::from(format!("{prefix}{:032x}", rand::random::<u128>()));
                match self.mkdir(&name, 0o700) {
                    Ok(()) => return self.open_dir(&name).map(|directory| (directory, name)),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate a unique staging directory",
            ))
        }

        pub(super) fn create_symlink(
            &self,
            target: &Path,
            name: &OsStr,
            _is_dir: bool,
        ) -> io::Result<()> {
            let target = CString::new(target.as_os_str().as_bytes())?;
            let name = c_name(name)?;
            // SAFETY: both strings are NUL-terminated and the descriptor is live.
            let result = unsafe {
                libc::symlinkat(target.as_ptr(), self.handle.as_raw_fd(), name.as_ptr())
            };
            cvt(result)
        }

        pub(super) fn rename_from_path(&self, source: &Path, name: &OsStr) -> io::Result<()> {
            let source = CString::new(source.as_os_str().as_bytes())?;
            let name = c_name(name)?;
            rename_exclusive(
                libc::AT_FDCWD,
                source.as_ptr(),
                self.handle.as_raw_fd(),
                name.as_ptr(),
            )
        }

        pub(super) fn rename_from_dir(
            &self,
            source: &Self,
            source_name: &OsStr,
            name: &OsStr,
        ) -> io::Result<()> {
            let source_name = c_name(source_name)?;
            let name = c_name(name)?;
            rename_exclusive(
                source.handle.as_raw_fd(),
                source_name.as_ptr(),
                self.handle.as_raw_fd(),
                name.as_ptr(),
            )
        }

        pub(super) fn link_from_path(&self, source: &Path, name: &OsStr) -> io::Result<()> {
            let source = CString::new(source.as_os_str().as_bytes())?;
            let name = c_name(name)?;
            // SAFETY: both strings are terminated and both descriptors are valid.
            let result = unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    self.handle.as_raw_fd(),
                    name.as_ptr(),
                    0,
                )
            };
            cvt(result)
        }

        pub(super) fn remove_empty_child(
            &self,
            name: &OsStr,
            child: Self,
        ) -> io::Result<()> {
            drop(child);
            let name = c_name(name)?;
            // SAFETY: `name` is terminated and the parent descriptor is live.
            let result = unsafe {
                libc::unlinkat(
                    self.handle.as_raw_fd(),
                    name.as_ptr(),
                    libc::AT_REMOVEDIR,
                )
            };
            cvt(result)
        }
    }

    fn open_root() -> io::Result<Directory> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).custom_flags(
            libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        );
        options.open(Path::new("/")).map(|handle| Directory { handle })
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(io::Error::from)
    }

    fn cvt(result: libc::c_int) -> io::Result<()> {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn parent_lookup_error(error: io::Error) -> io::Error {
        if error.raw_os_error() == Some(libc::ELOOP) {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "destination parent contains a symbolic link",
            )
        } else {
            error
        }
    }

    #[cfg(target_os = "linux")]
    fn rename_exclusive(
        source_dir: libc::c_int,
        source: *const libc::c_char,
        destination_dir: libc::c_int,
        destination: *const libc::c_char,
    ) -> io::Result<()> {
        // SAFETY: both names are terminated and both descriptors remain live.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                source_dir,
                source,
                destination_dir,
                destination,
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(target_os = "macos")]
    fn rename_exclusive(
        source_dir: libc::c_int,
        source: *const libc::c_char,
        destination_dir: libc::c_int,
        destination: *const libc::c_char,
    ) -> io::Result<()> {
        // SAFETY: both names are terminated and both descriptors remain live.
        let result = unsafe {
            libc::renameatx_np(
                source_dir,
                source,
                destination_dir,
                destination,
                libc::RENAME_EXCL,
            )
        };
        cvt(result)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn rename_exclusive(
        _source_dir: libc::c_int,
        _source: *const libc::c_char,
        _destination_dir: libc::c_int,
        _destination: *const libc::c_char,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "filesystem does not support an exclusive anchored rename",
        ))
    }
}

#[cfg(windows)]
#[allow(non_snake_case)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::mem::{align_of, size_of};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use std::ptr;

    type NtStatus = i32;
    type WinHandle = *mut c_void;

    const DELETE: u32 = 0x0001_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_LIST_DIRECTORY: u32 = 0x0001;
    const FILE_TRAVERSE: u32 = 0x0020;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_SHARE_READ: u32 = 0x0001;
    const FILE_SHARE_WRITE: u32 = 0x0002;
    const FILE_SHARE_DELETE: u32 = 0x0004;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0080;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const OPEN_EXISTING: u32 = 3;
    const FILE_OPEN: u32 = 1;
    const FILE_CREATE: u32 = 2;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
    const FILE_RENAME_INFO_CLASS: u32 = 3;
    const FILE_DISPOSITION_INFO_CLASS: u32 = 4;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xa000_000c;
    const SYMLINK_FLAG_RELATIVE: u32 = 1;

    #[repr(C)]
    struct UnicodeString {
        Length: u16,
        MaximumLength: u16,
        Buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        Length: u32,
        RootDirectory: WinHandle,
        ObjectName: *mut UnicodeString,
        Attributes: u32,
        SecurityDescriptor: *mut c_void,
        SecurityQualityOfService: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        StatusOrPointer: usize,
        Information: usize,
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtCreateFile(
            FileHandle: *mut WinHandle,
            DesiredAccess: u32,
            ObjectAttributes: *mut ObjectAttributes,
            IoStatusBlock: *mut IoStatusBlock,
            AllocationSize: *mut i64,
            FileAttributes: u32,
            ShareAccess: u32,
            CreateDisposition: u32,
            CreateOptions: u32,
            EaBuffer: *mut c_void,
            EaLength: u32,
        ) -> NtStatus;
        fn RtlNtStatusToDosError(Status: NtStatus) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            FileName: *const u16,
            DesiredAccess: u32,
            ShareMode: u32,
            SecurityAttributes: *mut c_void,
            CreationDisposition: u32,
            FlagsAndAttributes: u32,
            TemplateFile: WinHandle,
        ) -> WinHandle;
        fn SetFileInformationByHandle(
            File: WinHandle,
            FileInformationClass: u32,
            FileInformation: *const c_void,
            BufferSize: u32,
        ) -> i32;
        fn DeviceIoControl(
            Device: WinHandle,
            IoControlCode: u32,
            InputBuffer: *const c_void,
            InputBufferSize: u32,
            OutputBuffer: *mut c_void,
            OutputBufferSize: u32,
            BytesReturned: *mut u32,
            Overlapped: *mut c_void,
        ) -> i32;
    }

    pub(super) struct Directory {
        handle: File,
    }

    impl Directory {
        pub(super) fn open_or_create(path: &Path) -> io::Result<Self> {
            let (root, components) = split_root(path)?;
            let mut current = open_absolute(&root, directory_access())?;
            reject_reparse(&current)?;
            for name in components {
                current = match open_relative_dir(&current, &name, FILE_OPEN, false) {
                    Ok(directory) => directory,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        match open_relative_dir(&current, &name, FILE_CREATE, false) {
                            Ok(directory) => directory,
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                                open_relative_dir(&current, &name, FILE_OPEN, false)?
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) => return Err(error),
                };
                reject_reparse(&current)?;
            }
            Ok(Self { handle: current })
        }

        pub(super) fn try_clone(&self) -> io::Result<Self> {
            self.handle.try_clone().map(|handle| Self { handle })
        }

        pub(super) fn ensure_absent(&self, name: &OsStr) -> io::Result<()> {
            match open_relative(
                &self.handle,
                name,
                FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_OPEN,
                FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            ) {
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination already exists",
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }

        pub(super) fn create_file(&self, name: &OsStr) -> io::Result<File> {
            open_relative(
                &self.handle,
                name,
                GENERIC_WRITE
                    | FILE_READ_ATTRIBUTES
                    | FILE_WRITE_ATTRIBUTES
                    | SYNCHRONIZE,
                FILE_CREATE,
                FILE_NON_DIRECTORY_FILE
                    | FILE_SYNCHRONOUS_IO_NONALERT
                    | FILE_OPEN_REPARSE_POINT,
            )
        }

        pub(super) fn create_dir(&self, name: &OsStr) -> io::Result<Self> {
            open_relative_dir(&self.handle, name, FILE_CREATE, false).map(|handle| Self { handle })
        }

        pub(super) fn create_unique_dir(
            &self,
            prefix: &str,
        ) -> io::Result<(Self, OsString)> {
            for _ in 0..128 {
                let name = OsString::from(format!("{prefix}{:032x}", rand::random::<u128>()));
                match open_relative_dir(&self.handle, &name, FILE_CREATE, true) {
                    Ok(handle) => return Ok((Self { handle }, name)),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate a unique staging directory",
            ))
        }

        pub(super) fn create_symlink(
            &self,
            target: &Path,
            name: &OsStr,
            is_dir: bool,
        ) -> io::Result<()> {
            let kind = if is_dir {
                FILE_DIRECTORY_FILE
            } else {
                FILE_NON_DIRECTORY_FILE
            };
            let handle = open_relative(
                &self.handle,
                name,
                GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_CREATE,
                kind | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            )?;
            if let Err(error) = set_symlink_reparse_point(&handle, target) {
                let _ = mark_for_deletion(&handle);
                return Err(error);
            }
            Ok(())
        }

        pub(super) fn rename_from_path(&self, source: &Path, name: &OsStr) -> io::Result<()> {
            let source = open_absolute(
                source,
                DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            )?;
            rename_handle(&source, &self.handle, name)
        }

        pub(super) fn rename_from_dir(
            &self,
            source: &Self,
            source_name: &OsStr,
            name: &OsStr,
        ) -> io::Result<()> {
            let source = open_relative(
                &source.handle,
                source_name,
                DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_OPEN,
                FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            )?;
            rename_handle(&source, &self.handle, name)
        }

        pub(super) fn remove_empty_child(
            &self,
            _name: &OsStr,
            child: Self,
        ) -> io::Result<()> {
            mark_for_deletion(&child.handle)
        }
    }

    fn directory_access() -> u32 {
        FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE
    }

    fn open_relative_dir(
        parent: &File,
        name: &OsStr,
        disposition: u32,
        delete_access: bool,
    ) -> io::Result<File> {
        let mut access = directory_access();
        if delete_access {
            access |= DELETE;
        }
        let handle = open_relative(
            parent,
            name,
            access,
            disposition,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
        )?;
        reject_reparse(&handle)?;
        Ok(handle)
    }

    fn open_relative(
        parent: &File,
        name: &OsStr,
        access: u32,
        disposition: u32,
        options: u32,
    ) -> io::Result<File> {
        let mut name: Vec<u16> = name.encode_wide().collect();
        let byte_len = name
            .len()
            .checked_mul(size_of::<u16>())
            .and_then(|length| u16::try_from(length).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path component is too long"))?;
        let mut unicode = UnicodeString {
            Length: byte_len,
            MaximumLength: byte_len,
            Buffer: name.as_mut_ptr(),
        };
        let mut attributes = ObjectAttributes {
            Length: size_of::<ObjectAttributes>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: ptr::addr_of_mut!(unicode),
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: ptr::null_mut(),
            SecurityQualityOfService: ptr::null_mut(),
        };
        let mut status_block = IoStatusBlock {
            StatusOrPointer: 0,
            Information: 0,
        };
        let mut raw = ptr::null_mut();
        // SAFETY: all structures match the documented NT layout, buffers live
        // for the call, and the root directory handle remains open.
        let status = unsafe {
            NtCreateFile(
                ptr::addr_of_mut!(raw),
                access,
                ptr::addr_of_mut!(attributes),
                ptr::addr_of_mut!(status_block),
                ptr::null_mut(),
                FILE_ATTRIBUTE_NORMAL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                disposition,
                options,
                ptr::null_mut(),
                0,
            )
        };
        if status < 0 {
            return Err(nt_error(status));
        }
        // SAFETY: successful NtCreateFile returns a newly owned handle.
        Ok(unsafe { File::from_raw_handle(raw) })
    }

    fn open_absolute(path: &Path, access: u32) -> io::Result<File> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is terminated and all optional pointers are null.
        let raw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
            )
        };
        if raw as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateFileW returned a newly owned, non-invalid handle.
        Ok(unsafe { File::from_raw_handle(raw) })
    }

    fn reject_reparse(handle: &File) -> io::Result<()> {
        if handle.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "destination parent contains a reparse point",
            ))
        } else {
            Ok(())
        }
    }

    fn rename_handle(source: &File, destination: &File, name: &OsStr) -> io::Result<()> {
        let name: Vec<u16> = name.encode_wide().collect();
        let root_offset = align_up(size_of::<u8>(), align_of::<RawHandle>());
        let length_offset = root_offset + size_of::<RawHandle>();
        let name_offset = length_offset + size_of::<u32>();
        let name_bytes = name
            .len()
            .checked_mul(size_of::<u16>())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination is too long"))?;
        let buffer_len = name_offset
            .checked_add(name_bytes)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination is too long"))?;
        let words = buffer_len.div_ceil(size_of::<usize>());
        let mut buffer = vec![0_usize; words];
        let bytes = buffer.as_mut_ptr().cast::<u8>();
        // FILE_RENAME_INFO uses ReplaceIfExists = false, a destination root
        // handle, then the byte length and unterminated relative UTF-16 name.
        // SAFETY: `buffer` is aligned for handles and sized for every write.
        unsafe {
            *bytes = 0;
            ptr::write_unaligned(
                bytes.add(root_offset).cast::<RawHandle>(),
                destination.as_raw_handle(),
            );
            ptr::write_unaligned(bytes.add(length_offset).cast::<u32>(), name_bytes as u32);
            ptr::copy_nonoverlapping(name.as_ptr().cast::<u8>(), bytes.add(name_offset), name_bytes);
        }
        // SAFETY: the source and destination handles remain open and the
        // variable-sized FILE_RENAME_INFO buffer has the documented layout.
        let result = unsafe {
            SetFileInformationByHandle(
                source.as_raw_handle(),
                FILE_RENAME_INFO_CLASS,
                buffer.as_ptr().cast(),
                buffer_len as u32,
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn set_symlink_reparse_point(handle: &File, target: &Path) -> io::Result<()> {
        let print_name: Vec<u16> = target.as_os_str().encode_wide().collect();
        let substitute_name = symlink_substitute_name(target, &print_name);
        let substitute_bytes = substitute_name
            .len()
            .checked_mul(size_of::<u16>())
            .and_then(|length| u16::try_from(length).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "link target is too long"))?;
        let print_bytes = print_name
            .len()
            .checked_mul(size_of::<u16>())
            .and_then(|length| u16::try_from(length).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "link target is too long"))?;
        let path_bytes = usize::from(substitute_bytes) + usize::from(print_bytes);
        // REPARSE_DATA_BUFFER has an 8-byte common header followed by the
        // 12-byte symbolic-link header and its two unterminated UTF-16 names.
        let data_length = 12_usize
            .checked_add(path_bytes)
            .and_then(|length| u16::try_from(length).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "link target is too long"))?;
        let buffer_len = 8 + usize::from(data_length);
        let words = buffer_len.div_ceil(size_of::<u32>());
        let mut buffer = vec![0_u32; words];
        let bytes = buffer.as_mut_ptr().cast::<u8>();
        // SAFETY: the aligned buffer is sized for the documented symbolic-link
        // reparse layout and both source slices fit the calculated path area.
        unsafe {
            ptr::write_unaligned(bytes.cast::<u32>(), IO_REPARSE_TAG_SYMLINK);
            ptr::write_unaligned(bytes.add(4).cast::<u16>(), data_length);
            ptr::write_unaligned(bytes.add(8).cast::<u16>(), 0);
            ptr::write_unaligned(bytes.add(10).cast::<u16>(), substitute_bytes);
            ptr::write_unaligned(bytes.add(12).cast::<u16>(), substitute_bytes);
            ptr::write_unaligned(bytes.add(14).cast::<u16>(), print_bytes);
            ptr::write_unaligned(
                bytes.add(16).cast::<u32>(),
                if target.is_relative() {
                    SYMLINK_FLAG_RELATIVE
                } else {
                    0
                },
            );
            ptr::copy_nonoverlapping(
                substitute_name.as_ptr().cast::<u8>(),
                bytes.add(20),
                usize::from(substitute_bytes),
            );
            ptr::copy_nonoverlapping(
                print_name.as_ptr().cast::<u8>(),
                bytes.add(20 + usize::from(substitute_bytes)),
                usize::from(print_bytes),
            );
        }
        let mut returned = 0_u32;
        // SAFETY: the destination handle remains open and the input buffer has
        // the FSCTL_SET_REPARSE_POINT symbolic-link layout described above.
        let result = unsafe {
            DeviceIoControl(
                handle.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                buffer.as_ptr().cast(),
                buffer_len as u32,
                ptr::null_mut(),
                0,
                ptr::addr_of_mut!(returned),
                ptr::null_mut(),
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn symlink_substitute_name(target: &Path, encoded: &[u16]) -> Vec<u16> {
        if target.is_relative() {
            return encoded.to_vec();
        }
        let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
        let verbatim_unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
        let unc: Vec<u16> = r"\\".encode_utf16().collect();
        let nt_prefix: Vec<u16> = r"\??\".encode_utf16().collect();
        let nt_unc_prefix: Vec<u16> = r"\??\UNC\".encode_utf16().collect();
        if let Some(rest) = encoded.strip_prefix(&verbatim_unc) {
            return nt_unc_prefix.into_iter().chain(rest.iter().copied()).collect();
        }
        if let Some(rest) = encoded.strip_prefix(&verbatim) {
            return nt_prefix.into_iter().chain(rest.iter().copied()).collect();
        }
        if let Some(rest) = encoded.strip_prefix(&unc) {
            return nt_unc_prefix.into_iter().chain(rest.iter().copied()).collect();
        }
        nt_prefix.into_iter().chain(encoded.iter().copied()).collect()
    }

    fn mark_for_deletion(handle: &File) -> io::Result<()> {
        let delete = 1_i32;
        // SAFETY: the handle has DELETE access and the information buffer has
        // the documented FILE_DISPOSITION_INFO layout.
        let result = unsafe {
            SetFileInformationByHandle(
                handle.as_raw_handle(),
                FILE_DISPOSITION_INFO_CLASS,
                ptr::addr_of!(delete).cast(),
                size_of::<i32>() as u32,
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn split_root(path: &Path) -> io::Result<(PathBuf, Vec<OsString>)> {
        let mut components = path.components();
        let prefix = match components.next() {
            Some(Component::Prefix(prefix)) => prefix.as_os_str().to_os_string(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows destination is not absolute",
                ));
            }
        };
        if !matches!(components.next(), Some(Component::RootDir)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Windows destination has no root",
            ));
        }
        let mut root = PathBuf::from(prefix);
        root.push(std::path::MAIN_SEPARATOR_STR);
        let mut names = Vec::new();
        for component in components {
            match component {
                Component::Normal(name) => names.push(name.to_os_string()),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "destination parent contains an invalid component",
                    ));
                }
            }
        }
        Ok((root, names))
    }

    fn nt_error(status: NtStatus) -> io::Error {
        // SAFETY: converting an NTSTATUS does not dereference pointers.
        let code = unsafe { RtlNtStatusToDosError(status) };
        io::Error::from_raw_os_error(code as i32)
    }

    const fn align_up(value: usize, alignment: usize) -> usize {
        (value + alignment - 1) & !(alignment - 1)
    }
}
