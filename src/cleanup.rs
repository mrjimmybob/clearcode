//! Direct removal of confirmed artifact directories.
//!
//! Every candidate is authorized, and verified again immediately before it is removed. The policy
//! file of its owning project, found again on disk, is read again last of all and must say
//! `cleanup = true`: a plan never carries permission. Links inside it are
//! unlinked, never followed. Permissions, ownership and processes are left alone: whatever cannot
//! be removed is reported.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::authorization::{Authorizer, refusal};
use crate::discovery::Expected;
use crate::fs_safety::{Entry, EntryKind, Identity, Listing};
use crate::policy;
use crate::scan::{Scanner, Verification};

/// What happened to one candidate or native operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    /// The artifact disappeared before it was processed.
    AlreadyGone,
    /// Deliberately not processed because verification failed.
    Skipped,
    Failed,
}

/// Result of cleaning one path.
#[derive(Debug)]
pub struct Outcome {
    pub path: PathBuf,
    pub status: Status,
    /// Measured logical bytes removed, if it could be determined.
    pub reclaimed: Option<u64>,
    pub messages: Vec<String>,
}

impl Outcome {
    /// Creates an outcome that reclaimed nothing.
    pub fn new(path: &Path, status: Status, messages: Vec<String>) -> Self {
        Self { path: path.to_path_buf(), status, reclaimed: Some(0), messages }
    }
}

/// Checks that every candidate is in a permitted location.
///
/// # Errors
///
/// Returns all reasons for refusal. One unauthorized candidate makes the whole plan suspect.
pub fn authorize(authorizer: &Authorizer, candidates: &[Expected]) -> Result<(), Vec<String>> {
    let refusals: Vec<String> = candidates
        .iter()
        .filter_map(|c| Some(refusal(&c.path, &authorizer.check_path(&c.path).err()?)))
        .collect();
    if refusals.is_empty() { Ok(()) } else { Err(refusals) }
}

/// Removes exactly the planned candidates, in parallel, returning outcomes in order.
///
/// # Errors
///
/// Returns every reason for refusal if any candidate is not authorized. Nothing is removed then.
pub fn remove_all(
    scanner: &Scanner<'_>,
    authorizer: &Authorizer,
    candidates: &[Expected],
) -> Result<Vec<Outcome>, Vec<String>> {
    authorize(authorizer, candidates)?;
    let remove = |candidate| remove_one(scanner, authorizer, candidate);
    Ok(scanner.pool().install(|| candidates.par_iter().map(remove).collect()))
}

fn remove_one(scanner: &Scanner<'_>, authorizer: &Authorizer, expected: &Expected) -> Outcome {
    let path = &expected.path;
    let skip = |reason: String| Outcome::new(path, Status::Skipped, vec![reason]);
    let current = match scanner.verify(expected) {
        Verification::Confirmed(current) => current,
        Verification::Gone => return Outcome::new(path, Status::AlreadyGone, Vec::new()),
        Verification::Changed(reason) => return skip(reason),
    };
    // The owner and scope were found again on disk; the plan's project is not trusted.
    if let Some(refusal) = &current.cleanup_refusal {
        return skip(format!("no cleanup permission: {}", refusal.message));
    }
    // Verifying a large tree takes time, so these checks come last, right before removal.
    if let Err(reason) = authorizer.check_on_disk(path) {
        return skip(reason);
    }
    if !Identity::of(path).is_ok_and(|identity| identity == expected.identity) {
        return skip("changed while it was being verified".into());
    }
    // Mandatory and last: the owning project must permit removal right now.
    if let Err(reason) = policy::confirm_cleanup(current.owner()) {
        return skip(reason);
    }
    let mut failures = Failures::default();
    remove_candidate(path, &mut failures);
    if failures.count == 0 {
        let mut outcome = Outcome::new(path, Status::Done, Vec::new());
        outcome.reclaimed = Some(current.bytes);
        return outcome;
    }
    Outcome {
        path: path.clone(),
        status: Status::Failed,
        reclaimed: measure(path).ok().map(|left| current.bytes.saturating_sub(left)),
        messages: failures.into_messages(path),
    }
}

/// Logical size of a tree without following links; zero if it does not exist.
///
/// # Errors
///
/// Fails if any part cannot be read, because the size is then unknown.
pub fn measure(path: &Path) -> io::Result<u64> {
    let listing = match Listing::read(path, true) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    if let Some((_, error)) = listing.errors.into_iter().next() {
        return Err(error);
    }
    listing.entries.iter().try_fold(0, |total, entry| {
        let size = match entry.kind {
            EntryKind::Dir => measure(&path.join(&entry.name))?,
            _ => entry.len,
        };
        Ok(total + size)
    })
}

/// Removal errors, keeping only the first few descriptions.
#[derive(Debug, Default)]
struct Failures {
    count: usize,
    first: Vec<(PathBuf, String)>,
}

impl Failures {
    const KEPT: usize = 5;

    fn add(&mut self, path: PathBuf, reason: impl ToString) {
        self.count += 1;
        if self.first.len() < Self::KEPT {
            self.first.push((path, reason.to_string()));
        }
    }

    fn into_messages(self, base: &Path) -> Vec<String> {
        let hidden = self.count - self.first.len();
        let describe = |(path, reason): (PathBuf, String)| match path.strip_prefix(base) {
            Ok(inner) if !inner.as_os_str().is_empty() => format!("{}: {reason}", inner.display()),
            _ => reason,
        };
        let mut messages: Vec<_> = self.first.into_iter().map(describe).collect();
        if hidden > 0 {
            messages.push(format!("{hidden} more entries could not be removed"));
        }
        messages
    }
}

/// Removes a candidate, its top-level files last.
///
/// Most evidence, such as `CACHEDIR.TAG`, is a top-level file. Keeping those until everything
/// else is gone lets a later run recognize an artifact that could only be removed partially.
fn remove_candidate(path: &Path, failures: &mut Failures) {
    let listing = match Listing::read(path, false) {
        Ok(listing) => listing,
        Err(error) => return failures.add(path.to_path_buf(), error),
    };
    for (path, error) in &listing.errors {
        failures.add(path.clone(), error);
    }
    let (files, others): (Vec<_>, Vec<_>) =
        listing.entries.iter().partition(|entry| entry.kind == EntryKind::File);
    for entry in others {
        remove_entry(path, entry, failures);
    }
    if failures.count > 0 {
        return;
    }
    for entry in files {
        remove_entry(path, entry, failures);
    }
    if failures.count == 0
        && let Err(error) = fs::remove_dir(path)
    {
        failures.add(path.to_path_buf(), error);
    }
}

fn remove_entry(parent: &Path, entry: &Entry, failures: &mut Failures) {
    let path = parent.join(&entry.name);
    let result = match entry.kind {
        EntryKind::Dir => return remove_tree(&path, failures),
        EntryKind::File | EntryKind::Other => fs::remove_file(&path),
        EntryKind::Link => remove_link(&path),
        EntryKind::MountPoint | EntryKind::UnknownReparse => {
            Err(io::Error::other("mount point or unknown reparse point"))
        }
    };
    if let Err(error) = result {
        failures.add(path, error);
    }
}

/// Removes a directory tree, continuing past entries that cannot be removed.
fn remove_tree(path: &Path, failures: &mut Failures) {
    // The standard implementation works relative to open handles, so a directory replaced by a
    // link during removal is not followed. It stops at the first error without naming the entry.
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    let before = failures.count;
    match Listing::read(path, false) {
        Ok(listing) => {
            for (path, error) in &listing.errors {
                failures.add(path.clone(), error);
            }
            for entry in &listing.entries {
                remove_entry(path, entry, failures);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => return failures.add(path.to_path_buf(), error),
    }
    if failures.count == before
        && let Err(error) = fs::remove_dir(path)
    {
        failures.add(path.to_path_buf(), error);
    }
}

/// Removes a link itself, leaving its target untouched.
fn remove_link(path: &Path) -> io::Result<()> {
    // Windows removes junctions and directory symbolic links through the directory API.
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}
