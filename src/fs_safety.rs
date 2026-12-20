//! Link-safe directory enumeration and path validation.
//!
//! Internally all paths descend from one canonicalized root. On Windows that root keeps its
//! verbatim (`\\?\`) prefix, so long paths and names with trailing dots or spaces address exactly
//! the entry that was enumerated. The prefix is removed only for display.

use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

/// What a directory entry is, determined without following links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// Symbolic link, junction, mount point or other directory reparse point.
    Link,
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
        result.kind = EntryKind::Link;
    } else if file_type.is_dir() {
        // `DirEntry::metadata` does not traverse links.
        let metadata = entry.metadata()?;
        result.kind = if is_reparse_point(&metadata) { EntryKind::Link } else { EntryKind::Dir };
        result.device = device(&metadata);
    } else if file_type.is_file() {
        result.kind = EntryKind::File;
        if sizes {
            result.len = entry.metadata()?.len();
        }
    }
    Ok(result)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &Metadata) -> bool {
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
fn lexical_join(base: &Path, input: &Path) -> PathBuf {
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

fn strip_verbatim(text: &str) -> String {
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
