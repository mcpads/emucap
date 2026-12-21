//! Explicit host-filesystem authority for MCP file imports and exports.
//!
//! Roots are opened once at server startup. Requests can select only descendants of those roots,
//! and all security-sensitive I/O continues from retained directory handles.

use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::rooted_fs::{OutputSlot, RootedDirectory};

pub const EMUCAP_MEMORY_IMPORT_ROOT: &str = "EMUCAP_MEMORY_IMPORT_ROOT";
pub const EMUCAP_EXPORT_ROOT: &str = "EMUCAP_EXPORT_ROOT";

struct PinnedRoot {
    configured: PathBuf,
    canonical: PathBuf,
    directory: RootedDirectory,
}

impl PinnedRoot {
    fn open(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MCP filesystem root must be an absolute existing directory",
            ));
        }
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MCP filesystem root must be a real non-symlink directory",
            ));
        }
        let directory = RootedDirectory::open(path)?;
        let canonical = directory.canonical().to_path_buf();
        Ok(Self {
            configured: path.to_path_buf(),
            canonical,
            directory,
        })
    }

    fn requested_relative<'a>(
        &self,
        requested: &'a Path,
        allow_root: bool,
    ) -> io::Result<&'a Path> {
        if !requested.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "requested MCP path must be absolute",
            ));
        }
        let relative = requested
            .strip_prefix(&self.configured)
            .or_else(|_| requested.strip_prefix(&self.canonical))
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "requested MCP path is outside its configured root",
                )
            })?;
        if (!allow_root && relative.as_os_str().is_empty())
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "requested MCP path contains a non-member component",
            ));
        }
        Ok(relative)
    }
}

/// A cloneable read authority pinned to one startup-configured directory.
#[derive(Clone)]
pub struct MemoryImportRoot {
    root: Arc<PinnedRoot>,
}

impl MemoryImportRoot {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            root: Arc::new(PinnedRoot::open(path.as_ref())?),
        })
    }

    /// Open a regular, single-link file below the retained root without following any requested
    /// symlink component. All request failures deliberately share one non-oracular error.
    pub fn open_file(&self, requested: impl AsRef<Path>) -> io::Result<File> {
        self.open_file_inner(requested.as_ref())
            .map_err(|_| unauthorized_import())
    }

    /// Read a bounded member through the retained root handle. This pins the exact admitted file
    /// instead of validating a pathname and reopening it for byte-oriented MCP inputs.
    pub fn read_bounded_file(
        &self,
        requested: impl AsRef<Path>,
        max_bytes: u64,
    ) -> io::Result<Vec<u8>> {
        let file = self.open_file(requested)?;
        crate::path_safety::read_bounded_opened_regular_file(file, max_bytes)
    }

    fn open_file_inner(&self, requested: &Path) -> io::Result<File> {
        let relative = self.root.requested_relative(requested, false)?;
        let file = self.root.directory.open_regular_member(relative)?;
        require_single_link(&file)?;
        Ok(file)
    }

    /// Pin an existing real directory below the import root. Callers can enumerate only this
    /// directory and acquire member bytes through its retained handle.
    pub fn open_directory(&self, requested: impl AsRef<Path>) -> io::Result<MemoryImportDirectory> {
        self.open_directory_inner(requested.as_ref())
            .map_err(|_| unauthorized_import())
    }

    fn open_directory_inner(&self, requested: &Path) -> io::Result<MemoryImportDirectory> {
        let relative = self.root.requested_relative(requested, true)?;
        let directory = self.root.directory.open_directory_member(relative)?;
        let metadata = fs::symlink_metadata(requested)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "import directory must be an existing real directory",
            ));
        }
        let current = RootedDirectory::open(requested)?;
        if !current.same_identity(&directory)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "import directory no longer identifies an authorized directory",
            ));
        }
        Ok(MemoryImportDirectory {
            directory,
            path: current.canonical().to_path_buf(),
        })
    }
}

/// A retained import-directory handle used for bounded structured inputs such as regression cases.
pub struct MemoryImportDirectory {
    directory: RootedDirectory,
    path: PathBuf,
}

impl std::fmt::Debug for MemoryImportDirectory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MemoryImportDirectory")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl MemoryImportDirectory {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read one regular, single-link member relative to this retained directory.
    pub fn read_bounded_member(
        &self,
        relative: impl AsRef<Path>,
        max_bytes: u64,
    ) -> io::Result<Vec<u8>> {
        let file = self.directory.open_regular_member(relative.as_ref())?;
        require_single_link(&file)?;
        crate::path_safety::read_bounded_opened_regular_file(file, max_bytes)
    }

    /// Enumerate real immediate child directories while retaining each child by handle. The
    /// pathname is checked before and after enumeration; member access never relies on it.
    pub fn child_directories(&self, max_entries: usize) -> io::Result<Vec<Self>> {
        self.require_current_identity()?;
        let mut children = Vec::new();
        for (index, entry) in fs::read_dir(&self.path)?.enumerate() {
            if index >= max_entries {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "import directory contains too many entries",
                ));
            }
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "import directory entry is a symbolic link",
                ));
            }
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let relative = Path::new(&name);
            let directory = self.directory.open_directory_member(relative)?;
            children.push(Self {
                directory,
                path: self.path.join(name),
            });
        }
        self.require_current_identity()?;
        children.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(children)
    }

    fn require_current_identity(&self) -> io::Result<()> {
        let current = RootedDirectory::open(&self.path)?;
        if current.same_identity(&self.directory)? {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "import directory changed during enumeration",
            ))
        }
    }
}

/// A cloneable write authority pinned to one startup-configured directory.
#[derive(Clone)]
pub struct McpExportRoot {
    root: Arc<PinnedRoot>,
}

impl McpExportRoot {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            root: Arc::new(PinnedRoot::open(path.as_ref())?),
        })
    }

    /// Validate only the request's lexical membership. This is used when an already-reserved
    /// instruction snapshot is observed without touching its optional export destination, which
    /// may no longer have an existing parent.
    pub(crate) fn authorize_selected_path(&self, requested: impl AsRef<Path>) -> io::Result<()> {
        self.root
            .requested_relative(requested.as_ref(), false)
            .map(|_| ())
    }

    /// Admit a destination that does not exist yet. The returned slot pins its parent and can
    /// publish only with create-new semantics.
    pub fn admit_new_file(&self, requested: impl AsRef<Path>) -> io::Result<McpExportSlot> {
        let (slot, path) = self.admit_new_output(requested.as_ref())?;
        Ok(McpExportSlot { slot, path })
    }

    /// Admit a fresh directory leaf for a native producer. The parent remains pinned for the
    /// lifetime of the returned authority, while the producer receives only its canonical path.
    pub fn admit_new_directory(
        &self,
        requested: impl AsRef<Path>,
    ) -> io::Result<McpExportDirectorySlot> {
        let (slot, path) = self.admit_new_output(requested.as_ref())?;
        Ok(McpExportDirectorySlot { _slot: slot, path })
    }

    fn admit_new_output(&self, requested: &Path) -> io::Result<(OutputSlot, PathBuf)> {
        if !requested.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MCP export destination must be absolute",
            ));
        }
        let parent = requested.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "MCP export parent is missing")
        })?;
        let relative_parent = self.root.requested_relative(parent, true)?;
        let authorized_parent = self.root.directory.open_directory_member(relative_parent)?;
        let slot = OutputSlot::admit(requested)?;
        slot.require_parent_within(&self.root.canonical)?;
        slot.require_same_parent(&authorized_parent)?;
        slot.require_absent()?;
        let canonical_parent = fs::canonicalize(parent)?;
        if !canonical_parent.starts_with(&self.root.canonical) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "MCP export parent is outside the configured export root",
            ));
        }
        let leaf = requested.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "MCP export name is missing")
        })?;
        Ok((slot, canonical_parent.join(leaf)))
    }

    /// Check a path for diagnostics. A writer must retain the admitted directory instead.
    pub fn authorize_existing_directory(&self, requested: impl AsRef<Path>) -> io::Result<PathBuf> {
        Ok(self.admit_existing_directory(requested)?.path().to_owned())
    }

    /// Retain the selected directory across asynchronous admission and native execution.
    pub fn admit_existing_directory(
        &self,
        requested: impl AsRef<Path>,
    ) -> io::Result<McpExportDirectory> {
        let requested = requested.as_ref();
        let relative = self.root.requested_relative(requested, true)?;
        let authorized = self.root.directory.open_directory_member(relative)?;
        let metadata = fs::symlink_metadata(requested)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MCP export directory must be an existing real directory",
            ));
        }
        let current = RootedDirectory::open(requested)?;
        if !current.same_identity(&authorized)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "MCP export directory no longer identifies an authorized directory",
            ));
        }
        let canonical = current.canonical().to_path_buf();
        if !canonical.starts_with(&self.root.canonical) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "MCP export directory is outside the configured export root",
            ));
        }
        Ok(McpExportDirectory { directory: current })
    }
}

/// An existing output root authorized for one managed capture.
pub struct McpExportDirectory {
    directory: RootedDirectory,
}

impl std::fmt::Debug for McpExportDirectory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpExportDirectory")
            .field("path", &self.path())
            .finish_non_exhaustive()
    }
}

impl McpExportDirectory {
    pub fn path(&self) -> &Path {
        self.directory.canonical()
    }

    // The staging code uses native paths. Recheck both the canonical location
    // and the directory identity at each boundary where it resumes using them.
    pub(crate) fn require_current(&self, path: &Path) -> io::Result<()> {
        let current = RootedDirectory::open(path)?;
        if path != self.path()
            || current.canonical() != self.path()
            || !current.same_identity(&self.directory)?
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the selected export directory changed during capture",
            ));
        }
        Ok(())
    }
}

/// Retained authority for one fresh directory leaf created by a native producer.
pub struct McpExportDirectorySlot {
    _slot: OutputSlot,
    path: PathBuf,
}

impl std::fmt::Debug for McpExportDirectorySlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpExportDirectorySlot")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl McpExportDirectorySlot {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub struct McpExportSlot {
    slot: OutputSlot,
    path: PathBuf,
}

impl std::fmt::Debug for McpExportSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpExportSlot")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl McpExportSlot {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Some MinGW producers require an ordinary drive path. Expose it only
    /// when it addresses the exact retained directory and the same fresh leaf.
    #[cfg(windows)]
    pub fn windows_drive_path(&self) -> io::Result<&Path> {
        use std::path::Prefix;
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "native export requires an unambiguous local drive path",
            )
        };
        let canonical = self.path.to_str().ok_or_else(invalid)?;
        let path = Path::new(canonical.strip_prefix(r"\\?\").unwrap_or(canonical));
        if !path.is_absolute()
            || !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            || path.file_name() != self.path.file_name()
        {
            return Err(invalid());
        }
        let parent = RootedDirectory::open(path.parent().ok_or_else(invalid)?)?;
        if Some(parent.canonical()) != self.path.parent() {
            return Err(invalid());
        }
        self.slot.require_same_parent(&parent)?;
        self.slot.require_absent()?;
        Ok(path)
    }

    pub fn publish_new(&self, bytes: &[u8]) -> io::Result<()> {
        self.slot.publish_new(bytes)
    }

    /// Removes the destination only while it is an empty regular file.
    pub fn remove_if_empty(&self) -> io::Result<bool> {
        self.slot.remove_if_empty()
    }

    pub(crate) fn reject_parent_within(&self, root: &Path) -> io::Result<()> {
        self.slot.reject_parent_within(root)
    }
}

pub fn memory_import_root_from_env() -> io::Result<Option<MemoryImportRoot>> {
    configured_root_from_env(EMUCAP_MEMORY_IMPORT_ROOT, MemoryImportRoot::open)
}

pub fn mcp_export_root_from_env() -> io::Result<Option<McpExportRoot>> {
    configured_root_from_env(EMUCAP_EXPORT_ROOT, McpExportRoot::open)
}

fn configured_root_from_env<T>(
    name: &'static str,
    open: impl FnOnce(PathBuf) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(None);
    };
    open(PathBuf::from(value)).map(Some).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("{name} must name an absolute existing directory: {error}"),
        )
    })
}

fn unauthorized_import() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "input file is not an authorized regular import member",
    )
}

#[cfg(unix)]
fn require_single_link(file: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    if file.metadata()?.nlink() == 1 {
        Ok(())
    } else {
        Err(unauthorized_import())
    }
}

#[cfg(windows)]
fn require_single_link(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file handle and writable information structure remain live for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if information.nNumberOfLinks == 1 {
        Ok(())
    } else {
        Err(unauthorized_import())
    }
}

#[cfg(not(any(unix, windows)))]
fn require_single_link(_file: &File) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "single-link import validation is unsupported on this platform",
    ))
}
