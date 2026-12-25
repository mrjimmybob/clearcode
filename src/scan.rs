//! Resolves a scan request, runs the walk and aggregates its results.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::ThreadPool;

use crate::config::Config;
use crate::discovery::{
    Candidate, Category, Exclusions, Expected, Findings, Note, Progress, Project, Selection, Walker,
};
use crate::fs_safety::{self, device, resolve_existing};
use crate::technology::Technology;

/// The walk recurses once per directory level and rayon may nest stolen work on the same stack.
/// The memory is only reserved, not committed.
const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

/// What to scan. Paths are as supplied by the user.
#[derive(Debug, Default)]
pub struct ScanRequest {
    pub root: PathBuf,
    pub languages: Vec<Technology>,
    pub projects: Vec<PathBuf>,
    pub excludes: Vec<PathBuf>,
    pub jobs: Option<NonZeroUsize>,
    /// Measure files and artifacts. Project listing does not need it.
    pub measure: bool,
}

/// Results of a scan, sorted by path.
#[derive(Debug)]
pub struct ScanResult {
    pub root: PathBuf,
    /// Whether everything in scope could be read.
    pub complete: bool,
    pub duration: Duration,
    pub bytes: u64,
    pub files: u64,
    pub directories: u64,
    /// Projects matching the filters.
    pub projects: Vec<Arc<Project>>,
    pub candidates: Vec<Candidate>,
    pub issues: Vec<Note>,
    pub skipped: Vec<Note>,
}

/// A validated scan scope: root, filters, rules and worker pool.
///
/// Cleanup keeps the scanner so that it can verify candidates again under identical conditions.
#[derive(Debug)]
pub struct Scanner<'a> {
    root: PathBuf,
    root_device: u64,
    config: &'a Config,
    selection: Selection,
    excluded: Exclusions,
    /// Problems with the request itself, such as exclusions that match nothing.
    request_issues: Vec<Note>,
    measure: bool,
    pool: ThreadPool,
}

/// Result of verifying a candidate again.
#[derive(Debug)]
pub enum Verification {
    /// Still the same directory, with the same classification. Carries current measurements.
    Confirmed(Candidate),
    /// No longer exists.
    Gone,
    /// Must be left alone, with the reason.
    Changed(String),
}

impl<'a> Scanner<'a> {
    /// Validates a request.
    ///
    /// # Errors
    ///
    /// Fails for an invalid root or an invalid project or exclusion selection.
    pub fn new(request: &ScanRequest, config: &'a Config) -> Result<Self> {
        let root = fs_safety::resolve_root(&request.root)?;
        let mut request_issues = Vec::new();
        let excluded = resolve_exclusions(&root, request, config, &mut request_issues)?;
        let selection = Selection {
            languages: request.languages.clone(),
            projects: resolve_projects(&root, &request.projects)?,
            disabled: config.rules.disabled.clone(),
        };
        let jobs = request
            .jobs
            .or(config.scan.jobs)
            .or_else(|| thread::available_parallelism().ok())
            .map_or(1, NonZeroUsize::get);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .stack_size(WORKER_STACK_BYTES)
            .build()
            .context("cannot start filesystem workers")?;
        let root_device = device(&fs::metadata(&root)?);
        let measure = request.measure;
        Ok(Self { root, root_device, config, selection, excluded, request_issues, measure, pool })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The bounded worker pool, shared with cleanup.
    pub fn pool(&self) -> &ThreadPool {
        &self.pool
    }

    fn walker<'w>(
        &'w self,
        selection: &'w Selection,
        measure: bool,
        progress: &'w Progress,
    ) -> Walker<'w> {
        Walker {
            root: &self.root,
            root_device: self.root_device,
            custom_rules: &self.config.custom_rules,
            selection,
            excluded: &self.excluded,
            measure,
            progress,
            findings: Mutex::default(),
        }
    }

    /// Runs the read-only scan.
    ///
    /// # Errors
    ///
    /// Fails if a selected project was not detected. Unreadable entries below the root are
    /// reported in the result instead.
    pub fn scan(&self, progress: &Progress) -> Result<ScanResult> {
        let started = Instant::now();
        let walker = self.walker(&self.selection, self.measure, progress);
        let totals = self.pool.install(|| walker.walk());
        let mut found = into_findings(walker);
        for path in &self.selection.projects {
            if !found.projects.iter().any(|project| &project.path == path) {
                bail!("no project was detected at '{}'", path_for_message(path));
            }
        }
        found.issues.extend(self.request_issues.iter().cloned());
        found.projects.retain(|project| self.selection.includes(project));
        found.projects.sort_by(|a, b| a.path.cmp(&b.path));
        found.candidates.sort_by(|a, b| a.path.cmp(&b.path));
        for notes in [&mut found.issues, &mut found.skipped] {
            notes.sort_by(|a, b| (&a.path, &a.message).cmp(&(&b.path, &b.message)));
        }
        Ok(ScanResult {
            // An invalid policy is evaluated conservatively, but the result is not what was asked.
            complete: !found
                .issues
                .iter()
                .any(|issue| matches!(issue.category, Category::Access | Category::Policy)),
            root: self.root.clone(),
            duration: started.elapsed(),
            bytes: totals.bytes,
            files: totals.files,
            directories: totals.directories,
            projects: found.projects,
            candidates: found.candidates,
            issues: found.issues,
            skipped: found.skipped,
        })
    }

    /// Checks containment, type, identity, evidence and contents of one expected candidate, using
    /// the same code as the scan. Never looks for other candidates.
    pub fn verify(&self, expected: &Expected) -> Verification {
        match fs::symlink_metadata(&expected.path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Verification::Gone,
            Err(error) => return Verification::Changed(error.to_string()),
            Ok(_) => {}
        }
        // Select only this artifact, so that it is judged on its own.
        let selection = Selection {
            languages: vec![expected.technology],
            projects: vec![expected.project.clone()],
            disabled: self.config.rules.disabled.clone(),
        };
        let progress = Progress::default();
        let walker = self.walker(&selection, true, &progress);
        if let Err(error) = walker.revisit(&expected.path) {
            return Verification::Changed(error.to_string());
        }
        let found = into_findings(walker);
        match found.candidates.into_iter().find(|current| current.path == expected.path) {
            Some(current) if current.identity != expected.identity => {
                Verification::Changed("was replaced by another directory since the scan".into())
            }
            Some(current) if current.expected() != *expected => {
                Verification::Changed("is classified differently than during the scan".into())
            }
            Some(current) => Verification::Confirmed(current),
            None => {
                let notes = found.skipped.into_iter().chain(found.issues);
                let reason = notes
                    .filter(|note| note.path.starts_with(&expected.path))
                    .find(|note| note.category != Category::Link);
                Verification::Changed(reason.map_or_else(
                    || "is no longer a recognized artifact".into(),
                    |note| format!("is no longer eligible: {}", note.message),
                ))
            }
        }
    }
}

fn into_findings(walker: Walker<'_>) -> Findings {
    walker.findings.into_inner().unwrap_or_else(PoisonError::into_inner)
}

fn path_for_message(path: &Path) -> String {
    fs_safety::display_path(path).unwrap_or_else(|_| path.display().to_string())
}

fn resolve_exclusions(
    root: &Path,
    request: &ScanRequest,
    config: &Config,
    issues: &mut Vec<Note>,
) -> Result<Exclusions> {
    let mut exclusions = Exclusions::default();
    // Configured exclusions are shared by many scans, so ones that do not apply here are normal.
    let configured = config.scan.exclude.iter().map(|path| (path, false));
    for (input, explicit) in configured.chain(request.excludes.iter().map(|path| (path, true))) {
        match resolve_existing(root, input) {
            Some(path) if root.starts_with(&path) => {
                bail!("exclusion '{}' covers the whole scan root", input.display())
            }
            Some(path) if path.starts_with(root) => exclusions.insert(&path),
            _ if explicit => issues.push(Note {
                path: input.clone(),
                category: Category::Selection,
                message: "exclusion does not exist beneath the scan root".into(),
            }),
            _ => {}
        }
    }
    Ok(exclusions)
}

/// Resolves `--project` values against the working directory, then against the scan root.
fn resolve_projects(root: &Path, inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let current = env::current_dir().context("cannot determine the working directory")?;
    let resolve = |input: &PathBuf| {
        [current.as_path(), root]
            .into_iter()
            .filter_map(|base| resolve_existing(base, input))
            .find(|path| path.starts_with(root) && path.is_dir())
            .with_context(|| {
                format!("project '{}' is not a directory beneath the scan root", input.display())
            })
    };
    inputs.iter().map(resolve).collect()
}
