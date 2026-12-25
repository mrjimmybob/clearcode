//! Link-safe directory enumeration and path validation.
//!
//! Internally all paths descend from one canonicalized root. On Windows that root keeps its
//! verbatim (`\\?\`) prefix, so long paths and names with trailing dots or spaces address exactly
//! the entry that was enumerated. The prefix is removed only for display.

use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

/// What a directory entry is, determined without following links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// Symbolic link or junction. Removing one never affects its target.
    Link,
    /// A Windows volume mounted on a directory. Unix mounts are recognized by `Entry::device`.
    MountPoint,
    /// A Windows reparse point that is neither a symbolic link nor a junction.
    UnknownReparse,
    /// Sockets, devices and similar entries.
    Other,
}

/// One immediate child of a directory.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: OsString,
    pub kind: EntryKind,
    /// Logical length; zero unless sizes were requested and this is a file.
    pub len: u64,
    /// Filesystem identity of a directory; always zero on Windows, where mounts are reparse points.
    pub device: u64,
}

/// The immediate contents of a directory, sorted by name.
#[derive(Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Entries that could not be read.
    pub errors: Vec<(PathBuf, io::Error)>,
}

impl Listing {
    /// Reads a directory without following links. File sizes are only read when `sizes` is set.
    pub fn read(path: &Path, sizes: bool) -> io::Result<Self> {
        let mut listing = Self::default();
        for entry in fs::read_dir(path)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    listing.errors.push((path.to_path_buf(), error));
                    continue;
                }
            };
            match classify_entry(&entry, sizes) {
                Ok(entry) => listing.entries.push(entry),
                Err(error) => listing.errors.push((entry.path(), error)),
            }
        }
        listing.entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(listing)
    }

    fn names(&self, kind: EntryKind) -> impl Iterator<Item = &str> {
        self.entries.iter().filter(move |e| e.kind == kind).filter_map(|e| e.name.to_str())
    }

    /// Names of regular files that are valid Unicode.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.names(EntryKind::File)
    }

    /// Names of real subdirectories that are valid Unicode.
    pub fn dirs(&self) -> impl Iterator<Item = &str> {
        self.names(EntryKind::Dir)
    }

    pub fn has_file(&self, name: &str) -> bool {
        self.files().any(|file| same_name(file, name))
    }

    pub fn has_dir(&self, name: &str) -> bool {
        self.dirs().any(|dir| same_name(dir, name))
    }
}

fn classify_entry(entry: &fs::DirEntry, sizes: bool) -> io::Result<Entry> {
    let file_type = entry.file_type()?;
    let mut result = Entry { name: entry.file_name(), kind: EntryKind::Other, len: 0, device: 0 };
    if file_type.is_symlink() {
        result.kind = link_kind(&entry.path());
    } else if cfg!(windows) && is_reparse_point(&entry.metadata()?) {
        result.kind = EntryKind::UnknownReparse;
    } else if file_type.is_dir() {
        // `DirEntry::metadata` does not traverse links.
        result.kind = EntryKind::Dir;
        result.device = device(&entry.metadata()?);
    } else if file_type.is_file() {
        result.kind = EntryKind::File;
        if sizes {
            result.len = entry.metadata()?.len();
        }
    }
    Ok(result)
}

/// Distinguishes links that are safe to remove from other name surrogates.
///
/// The standard library reports every Windows name surrogate as a symbolic link, but only reads
/// the targets of real symbolic links and junctions. Anything else is therefore unknown.
fn link_kind(path: &Path) -> EntryKind {
    if !cfg!(windows) {
        return EntryKind::Link;
    }
    match fs::read_link(path) {
        Ok(target) if is_volume_path(&target) => EntryKind::MountPoint,
        Ok(_) => EntryKind::Link,
        Err(_) => EntryKind::UnknownReparse,
    }
}

/// Whether a junction target names a volume (`\\?\Volume{GUID}\`) instead of a directory.
fn is_volume_path(target: &Path) -> bool {
    let target = target.to_string_lossy().to_ascii_lowercase();
    target.trim_start_matches(['\\', '?', '.']).starts_with("volume{")
}

/// Identifies a directory independently of its name, to detect replacement after a scan.
///
/// The creation time guards against a filesystem reusing the number of a deleted directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    volume: u64,
    index: u64,
    /// Nanoseconds since the Unix epoch, where the filesystem records it.
    created: Option<u64>,
}

impl Identity {
    /// Reads the identity of `path` itself, without following a link.
    #[cfg(unix)]
    pub fn of(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self { volume: metadata.dev(), index: metadata.ino(), created: created(&metadata) })
    }

    /// Reads the identity of `path` itself, without following a link.
    #[cfg(windows)]
    pub fn of(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        // No access rights are needed to query a handle.
        let file = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let information = winapi_util::file::information(&file)?;
        Ok(Self {
            volume: information.volume_serial_number(),
            index: information.file_index(),
            created: created(&file.metadata()?),
        })
    }

    pub fn is_same_volume(&self, other: &Self) -> bool {
        self.volume == other.volume
    }
}

fn created(metadata: &Metadata) -> Option<u64> {
    let since_epoch = metadata.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since_epoch.as_nanos()).ok()
}

/// Writes a file through a temporary one, so an existing file is replaced only on success.
///
/// # Errors
///
/// Fails if the file cannot be written; an existing file is then unchanged.
pub fn write_atomically(path: &Path, content: &str) -> Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let write = || -> io::Result<()> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(".clearcode-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Like a normally created file; the process umask still applies.
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
        let mut file = builder.tempfile_in(directory)?;
        file.write_all(content.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    };
    write().with_context(|| format!("cannot write '{}'", path.display()))
}

/// Whether `path` is the root of a filesystem or volume.
pub fn is_filesystem_root(path: &Path) -> io::Result<bool> {
    let Some(parent) = path.parent() else { return Ok(true) };
    Ok(device(&fs::metadata(path)?) != device(&fs::metadata(parent)?))
}

/// Whether an entry is a Windows reparse point of any kind.
#[cfg(windows)]
pub fn is_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Whether an entry is a Windows reparse point of any kind.
#[cfg(not(windows))]
pub fn is_reparse_point(_metadata: &Metadata) -> bool {
    false
}

/// Filesystem identifier used to detect mount points.
#[cfg(unix)]
pub fn device(metadata: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.dev()
}

/// Filesystem identifier used to detect mount points; unused on this platform.
#[cfg(not(unix))]
pub fn device(_metadata: &Metadata) -> u64 {
    0
}

/// Compares file names using the platform's usual case sensitivity.
pub fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Whether a name denotes Git metadata (a repository directory, or a worktree/submodule file).
pub fn is_git_metadata(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| same_name(name, ".git"))
}

/// Resolves the scan root to an absolute, link-free path and checks that it is a directory.
pub fn resolve_root(path: &Path) -> Result<PathBuf> {
    let root = fs::canonicalize(path)
        .with_context(|| format!("cannot access scan root '{}'", path.display()))?;
    if !fs::metadata(&root)?.is_dir() {
        bail!("scan root '{}' is not a directory", path.display());
    }
    Ok(root)
}

/// Resolves `input` against `base` without following a link in its final component.
///
/// Links in parent components are resolved so the result is comparable with enumerated paths.
/// Returns `None` if the path does not exist.
pub fn resolve_existing(base: &Path, input: &Path) -> Option<PathBuf> {
    let joined = lexical_join(base, input);
    let is_link = fs::symlink_metadata(&joined).ok()?.file_type().is_symlink();
    match (is_link, joined.parent(), joined.file_name()) {
        (true, Some(parent), Some(name)) => Some(fs::canonicalize(parent).ok()?.join(name)),
        _ => fs::canonicalize(&joined).ok(),
    }
}

/// Joins paths and removes `.` and `..` components, which verbatim Windows paths do not allow.
pub fn lexical_join(base: &Path, input: &Path) -> PathBuf {
    let mut result = if input.is_absolute() { PathBuf::new() } else { base.to_path_buf() };
    for component in input.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other),
        }
    }
    result
}

/// Renders an absolute path for users, refusing lossy conversion.
pub fn display_path(path: &Path) -> Result<String> {
    let text =
        path.to_str().ok_or_else(|| anyhow!("path cannot be represented as UTF-8: {path:?}"))?;
    Ok(strip_verbatim(text))
}

/// Removes the Windows verbatim prefix from an absolute path.
pub fn strip_verbatim(text: &str) -> String {
    if !cfg!(windows) {
        return text.to_owned();
    }
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else {
        text.strip_prefix(r"\\?\").unwrap_or(text).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn verbatim_prefixes_are_hidden() {
        assert_eq!(strip_verbatim(r"\\?\D:\My Work\ñ"), r"D:\My Work\ñ");
        assert_eq!(strip_verbatim(r"\\?\UNC\server\share\x"), r"\\server\share\x");
    }

    #[test]
    fn volume_mount_points_are_not_junctions() {
        assert!(is_volume_path(Path::new(r"\\?\Volume{01234567-0000}\")));
        assert!(is_volume_path(Path::new(r"Volume{01234567-0000}\")));
        assert!(!is_volume_path(Path::new(r"D:\Volume{x}")));
    }

    #[test]
    fn identity_survives_renaming_but_not_replacement() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let (a, b) = (temp.path().join("a"), temp.path().join("b"));
        fs::create_dir(&a)?;
        let original = Identity::of(&a)?;
        fs::rename(&a, &b)?;
        fs::create_dir(&a)?;
        assert_eq!(Identity::of(&b)?, original);
        assert_ne!(Identity::of(&a)?, original);
        Ok(())
    }

    #[test]
    fn lexical_join_removes_dots() {
        let base = Path::new("root").join("a");
        assert_eq!(lexical_join(&base, Path::new("./../b")), Path::new("root").join("b"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_rejected() {
        use std::os::unix::ffi::OsStrExt;
        assert!(display_path(Path::new(OsStr::from_bytes(b"/tmp/\xff"))).is_err());
    }
}
