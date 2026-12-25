//! Per-project policy files.
//!
//! A file named `.clearcode` in a detected project root states whether that project's artifacts
//! may be removed (`cleanup`, default false) and whether they are excluded from backups
//! (`exclude_artifacts`, default true). The two settings are independent.
//!
//! Permission to remove is never assumed: a missing, empty, unreadable, malformed or linked policy
//! file, an omitted `cleanup` field and `cleanup = false` all forbid it, and it is never inherited.
//! The file is read again immediately before anything is removed.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::discovery::Project;
use crate::fs_safety::{is_reparse_point, strip_verbatim, write_atomically};

/// Name of a policy file in a project root.
pub const FILE_NAME: &str = ".clearcode";
/// Real policies are two short lines; anything much larger is not one.
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    cleanup: Option<bool>,
    exclude_artifacts: Option<bool>,
}

/// The policy file in one project root, as found on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Local {
    #[default]
    Missing,
    /// A valid file. Omitted fields are `None`.
    Valid { cleanup: Option<bool>, exclude_artifacts: Option<bool> },
    /// Unreadable, unsafe or malformed, with the reason. Grants nothing.
    Invalid(String),
}

/// Whether a project has a policy of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Unconfigured,
    Configured,
    Invalid,
}

/// The effective policy of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub local: Local,
    /// Only true for an explicit `cleanup = true` in the project's own valid file.
    pub cleanup: bool,
    pub exclude_artifacts: bool,
    /// The enclosing project whose policy supplied `exclude_artifacts`, if it was inherited.
    pub inherited_from: Option<PathBuf>,
}

impl Default for Policy {
    fn default() -> Self {
        Self::resolve(Local::Missing, std::iter::empty())
    }
}

impl Policy {
    /// Combines a project's own file with the projects enclosing it, nearest first.
    ///
    /// Only the backup setting is inherited, from the nearest enclosing project with a valid file.
    /// An invalid file disables both settings for its own project.
    pub fn resolve<'a>(local: Local, mut enclosing: impl Iterator<Item = &'a Project>) -> Self {
        let (cleanup, exclude_artifacts, inherited_from) = match &local {
            Local::Invalid(_) => (false, false, None),
            Local::Valid { cleanup, exclude_artifacts } => {
                (*cleanup == Some(true), exclude_artifacts.unwrap_or(true), None)
            }
            Local::Missing => {
                let valid =
                    |project: &&Project| matches!(project.policy.local, Local::Valid { .. });
                match enclosing.find(valid) {
                    Some(parent) => {
                        (false, parent.policy.exclude_artifacts, Some(parent.path.clone()))
                    }
                    None => (false, true, None),
                }
            }
        };
        Self { local, cleanup, exclude_artifacts, inherited_from }
    }

    pub fn status(&self) -> Status {
        match self.local {
            Local::Missing => Status::Unconfigured,
            Local::Valid { .. } => Status::Configured,
            Local::Invalid(_) => Status::Invalid,
        }
    }
}

/// Why an artifact is retained instead of being removed or excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// A project in scope has no policy file.
    Unconfigured,
    /// A policy in scope does not enable the operation.
    Disabled,
    /// A policy in scope cannot be read or is malformed.
    InvalidPolicy,
    /// The artifact lies in a protected location (cleanup only).
    ProtectedLocation,
}

/// An artifact that must be retained, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reason: Reason,
    pub message: String,
}

impl Refusal {
    pub fn new(reason: Reason, message: String) -> Self {
        Self { reason, message }
    }
}

/// The projects whose policies govern backup exclusion of an artifact: every detected project
/// enclosing it, nearest first, up to and including its owner. Excluding an artifact must not
/// override the backup policy of a nested project between the owner and the artifact. Cleanup is
/// decided by the owner alone.
pub fn scope<'a>(enclosing: &'a [Arc<Project>], owner: &Project) -> &'a [Arc<Project>] {
    match enclosing.iter().position(|project| project.path == owner.path) {
        Some(index) => &enclosing[..=index],
        // Unreachable for scanned candidates; fail towards the larger scope.
        None => enclosing,
    }
}

/// Why the owner's policy, as already read, does not permit removal, or `None` if it does.
pub fn cleanup_refusal(owner: &Project) -> Option<Refusal> {
    cleanup_refusal_of(&owner.path, &owner.policy.local)
}

fn cleanup_refusal_of(project: &Path, local: &Local) -> Option<Refusal> {
    let project = shown(project);
    match local {
        Local::Valid { cleanup: Some(true), .. } => None,
        Local::Valid { cleanup: Some(false), .. } => {
            Some(Refusal::new(Reason::Disabled, format!("project {project} has cleanup = false")))
        }
        Local::Valid { cleanup: None, .. } => Some(Refusal::new(
            Reason::Disabled,
            format!("the policy of project {project} does not set cleanup = true"),
        )),
        Local::Missing => Some(Refusal::new(
            Reason::Unconfigured,
            format!("project {project} has no {FILE_NAME} file with cleanup = true"),
        )),
        Local::Invalid(error) => Some(Refusal::new(
            Reason::InvalidPolicy,
            format!("the policy of project {project} is invalid: {error}"),
        )),
    }
}

/// Why the artifact must stay in backups, or `None` if it may be excluded.
pub fn exclusion_refusal(scope: &[Arc<Project>]) -> Option<Refusal> {
    scope.iter().find_map(|project| {
        let path = shown(&project.path);
        let policy = &project.policy;
        if let Local::Invalid(error) = &policy.local {
            let message = format!("the policy of project {path} is invalid: {error}");
            return Some(Refusal::new(Reason::InvalidPolicy, message));
        }
        if policy.exclude_artifacts {
            return None;
        }
        let message = match &policy.inherited_from {
            Some(parent) => {
                format!("project {path} inherits exclude_artifacts = false from {}", shown(parent))
            }
            None => format!("project {path} has exclude_artifacts = false"),
        };
        Some(Refusal::new(Reason::Disabled, message))
    })
}

/// Reads the owning project's policy again and requires it to permit removal now.
///
/// This is the final permission check of the deletion path. It trusts nothing read earlier.
///
/// # Errors
///
/// Returns why the owner's current policy does not permit removal.
pub fn confirm_cleanup(owner: &Project) -> Result<(), String> {
    match cleanup_refusal_of(&owner.path, &read(&owner.path)) {
        Some(refusal) => Err(format!("no cleanup permission: {}", refusal.message)),
        None => Ok(()),
    }
}

/// Reads the policy file in a project root.
pub fn read(project: &Path) -> Local {
    match read_file(&project.join(FILE_NAME)) {
        Ok(None) => Local::Missing,
        Ok(Some(bytes)) => parse(&bytes),
        Err(error) => Local::Invalid(error),
    }
}

/// Parses the contents of a policy file.
pub fn parse(bytes: &[u8]) -> Local {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Local::Invalid("is not valid UTF-8".into());
    };
    match toml::from_str::<Fields>(text) {
        Ok(fields) => {
            Local::Valid { cleanup: fields.cleanup, exclude_artifacts: fields.exclude_artifacts }
        }
        Err(error) => Local::Invalid(format!("malformed: {}", error.message().trim())),
    }
}

/// Reads a regular file with a single name, without following a link to it.
///
/// Returns `None` if there is no such entry, and a reason if the entry cannot grant anything.
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let unreadable = |error: io::Error| format!("cannot be read: {error}");
    let before = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable(error)),
        Ok(metadata) => metadata,
    };
    check_regular(&before)?;
    let file = open(path).map_err(unreadable)?;
    let opened = file.metadata().map_err(unreadable)?;
    check_regular(&opened)?;
    check_single(path, &before, &opened, &file)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("is larger than {MAX_BYTES} bytes"));
    }
    Ok(Some(bytes))
}

fn check_regular(metadata: &Metadata) -> Result<(), String> {
    if metadata.file_type().is_symlink() || is_reparse_point(metadata) {
        return Err("is a link or reparse point, which grants nothing".into());
    }
    if !metadata.is_file() {
        return Err("is not a regular file".into());
    }
    Ok(())
}

#[cfg(unix)]
fn open(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Opens the entry itself, so a link that replaced the file is detected rather than followed.
#[cfg(windows)]
fn open(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)
}

/// Requires the opened file to be the entry that was inspected, with no other name.
#[cfg(unix)]
fn check_single(
    _path: &Path,
    before: &Metadata,
    opened: &Metadata,
    _file: &File,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
        return Err("was replaced while it was read".into());
    }
    if opened.nlink() != 1 {
        return Err("has several hard links, which grants nothing".into());
    }
    Ok(())
}

/// Requires a single name, spelled exactly like [`FILE_NAME`] despite case-insensitive lookup.
#[cfg(windows)]
fn check_single(
    path: &Path,
    _before: &Metadata,
    _opened: &Metadata,
    file: &File,
) -> Result<(), String> {
    let information =
        winapi_util::file::information(file).map_err(|error| format!("cannot be read: {error}"))?;
    if information.number_of_links() != 1 {
        return Err("has several hard links, which grants nothing".into());
    }
    exact_name(path)
}

/// On Windows, `.CLEARCODE` would be found when looking for `.clearcode`.
#[cfg(windows)]
fn exact_name(path: &Path) -> Result<(), String> {
    let actual = fs::canonicalize(path).map_err(|error| format!("cannot be read: {error}"))?;
    if actual.file_name() == Some(std::ffi::OsStr::new(FILE_NAME)) {
        Ok(())
    } else {
        Err(format!("must be named exactly {FILE_NAME}"))
    }
}

#[cfg(not(windows))]
fn exact_name(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// What `setup` writes for a mode.
pub fn content(cleanup: bool, exclude_artifacts: bool) -> String {
    format!("cleanup = {cleanup}\nexclude_artifacts = {exclude_artifacts}\n")
}

/// What writing a policy file did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Created,
    Updated,
    Unchanged,
}

/// Creates or replaces the policy file of a project with `content`.
///
/// Existing settings, valid or not, are replaced. The file is written through a temporary file
/// in the same directory, which replaces the directory entry and never writes through a link.
///
/// # Errors
///
/// Refuses a project that is no longer reached without links inside `root`, and a policy entry
/// that is a link, reparse point or anything other than a regular file. Reports I/O errors.
pub fn write(project: &Path, root: &Path, content: &str) -> Result<Written, String> {
    let real = fs::canonicalize(project).map_err(|error| format!("cannot be accessed: {error}"))?;
    if real != project || !project.starts_with(root) {
        return Err("is no longer reached without links inside the selected root".into());
    }
    let path = project.join(FILE_NAME);
    let exists = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("{FILE_NAME} cannot be inspected: {error}")),
        Ok(metadata) => {
            check_regular(&metadata)
                .map_err(|error| format!("{FILE_NAME} {error}; not replaced"))?;
            exact_name(&path).map_err(|error| format!("{FILE_NAME} {error}; not replaced"))?;
            true
        }
    };
    if exists && read_file(&path).ok().flatten().as_deref() == Some(content.as_bytes()) {
        return Ok(Written::Unchanged);
    }
    write_atomically(&path, content).map_err(|error| format!("{error:#}"))?;
    Ok(if exists { Written::Updated } else { Written::Created })
}

fn shown(path: &Path) -> String {
    strip_verbatim(&path.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(cleanup: Option<bool>, exclude_artifacts: Option<bool>) -> Local {
        Local::Valid { cleanup, exclude_artifacts }
    }

    #[test]
    fn only_explicit_true_permits_cleanup() {
        assert_eq!(parse(b""), valid(None, None));
        assert_eq!(parse(b"\xef\xbb\xbfcleanup = true\n"), valid(Some(true), None));
        assert_eq!(parse(b"exclude_artifacts = false"), valid(None, Some(false)));
        assert_eq!(parse(content(true, false).as_bytes()), valid(Some(true), Some(false)));
        for text in [
            &b"cleanup = \"true\""[..],
            b"cleanup = 1",
            b"cleanup = yes",
            b"Cleanup = true",
            b"cleanup = true\nforce = true",
            b"cleanup = true\ncleanup = true",
            b"[cleanup]",
            b"\xff",
        ] {
            assert!(matches!(parse(text), Local::Invalid(_)), "{}", String::from_utf8_lossy(text));
        }
        let permits = |local: Local| Policy::resolve(local, std::iter::empty()).cleanup;
        assert!(permits(valid(Some(true), None)));
        for local in [
            Local::Missing,
            valid(None, None),
            valid(Some(false), Some(true)),
            Local::Invalid("x".into()),
        ] {
            assert!(!permits(local.clone()), "{local:?}");
        }
    }

    #[test]
    fn defaults_and_invalid_files() {
        let resolve = |local| Policy::resolve(local, std::iter::empty());
        assert!(resolve(Local::Missing).exclude_artifacts);
        assert!(resolve(valid(Some(true), None)).exclude_artifacts);
        assert!(!resolve(valid(None, Some(false))).exclude_artifacts);
        let invalid = resolve(Local::Invalid("x".into()));
        assert!(!invalid.cleanup && !invalid.exclude_artifacts);
    }

    fn project(path: &str, local: Local, enclosing: &[Arc<Project>]) -> Arc<Project> {
        let policy = Policy::resolve(local, enclosing.iter().map(|p| &**p));
        Arc::new(Project { path: PathBuf::from(path), policy, ..Project::default() })
    }

    #[test]
    fn backup_settings_are_inherited_but_cleanup_never_is() {
        let parent = project("p", valid(Some(true), Some(false)), &[]);
        let missing = project("p/a", Local::Missing, &[Arc::clone(&parent)]);
        assert!(!missing.policy.exclude_artifacts && !missing.policy.cleanup);
        assert_eq!(missing.policy.inherited_from, Some(PathBuf::from("p")));
        // A nested project's own file wins, with defaults for omitted fields.
        let own = project("p/b", valid(None, None), &[Arc::clone(&parent)]);
        assert!(own.policy.exclude_artifacts);
        // An invalid parent is passed over in favour of the next valid one, or the defaults.
        let broken = project("p/c", Local::Invalid("x".into()), &[Arc::clone(&parent)]);
        let below = project("p/c/d", Local::Missing, &[Arc::clone(&broken), Arc::clone(&parent)]);
        assert!(!below.policy.exclude_artifacts);
        let alone = project("q", Local::Invalid("x".into()), &[]);
        assert!(project("q/d", Local::Missing, &[alone]).policy.exclude_artifacts);
    }

    #[test]
    fn cleanup_depends_on_the_owner_and_exclusion_on_the_whole_scope() {
        let parent = project("p", valid(Some(false), None), &[]);
        let nested = project("p/n", valid(Some(true), Some(false)), &[Arc::clone(&parent)]);
        let enclosing = [Arc::clone(&nested), Arc::clone(&parent)];
        assert_eq!(scope(&enclosing, &parent).len(), 2);
        assert_eq!(scope(&enclosing, &nested).len(), 1);
        // A nested project's own permission counts regardless of its parent, and vice versa.
        assert!(cleanup_refusal(&nested).is_none());
        let refusal = cleanup_refusal(&parent).expect("refused");
        assert_eq!(refusal.reason, Reason::Disabled);
        assert!(cleanup_refusal(&project("q", Local::Missing, &[])).is_some());
        // Excluding the parent's artifact inside the nested project would override its policy.
        let refusal = exclusion_refusal(scope(&enclosing, &parent)).expect("refused");
        assert_eq!(refusal.reason, Reason::Disabled);
        assert!(refusal.message.contains("p/n") || refusal.message.contains(r"p\n"));
        assert!(exclusion_refusal(&[parent]).is_none());
    }

    #[test]
    fn files_are_read_only_if_safe() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let project = fs::canonicalize(temp.path())?;
        assert_eq!(read(&project), Local::Missing);
        let owner = Project { path: project.clone(), ..Project::default() };
        assert!(confirm_cleanup(&owner).is_err());
        let path = project.join(FILE_NAME);
        fs::write(&path, "cleanup = true")?;
        assert_eq!(read(&project), valid(Some(true), None));
        assert!(confirm_cleanup(&owner).is_ok());
        fs::write(&path, "x".repeat(MAX_BYTES as usize + 1))?;
        assert!(matches!(read(&project), Local::Invalid(_)));
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert!(matches!(read(&project), Local::Invalid(_)));
        fs::remove_dir(&path)?;

        let elsewhere = project.join("elsewhere");
        fs::write(&elsewhere, "cleanup = true")?;
        fs::hard_link(&elsewhere, &path)?;
        assert!(matches!(read(&project), Local::Invalid(error) if error.contains("hard links")));
        Ok(())
    }

    #[test]
    fn writing_replaces_files_but_not_links_or_directories() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        let project = root.join("p");
        fs::create_dir(&project)?;
        let text = content(true, true);
        assert_eq!(write(&project, &root, &text), Ok(Written::Created));
        assert_eq!(write(&project, &root, &text), Ok(Written::Unchanged));
        fs::write(project.join(FILE_NAME), "not = [toml")?;
        assert_eq!(write(&project, &root, &text), Ok(Written::Updated));
        assert_eq!(fs::read_to_string(project.join(FILE_NAME))?, text);
        assert_eq!(read(&project), valid(Some(true), Some(true)));
        // Nothing outside the root, and no temporary files left behind.
        assert!(write(&root, &project, &text).is_err());
        assert_eq!(fs::read_dir(&project)?.count(), 1);

        fs::remove_file(project.join(FILE_NAME))?;
        fs::create_dir(project.join(FILE_NAME))?;
        assert!(write(&project, &root, &text).is_err());
        assert!(project.join(FILE_NAME).is_dir());
        Ok(())
    }
}
