//! Single-pass project discovery and measurement.
//!
//! One top-down parallel walk does everything. Each directory is listed once, classified against
//! the projects above it, checked for project markers, and measured. Only per-directory aggregates
//! travel back up, so memory use does not depend on the number of files.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use glob::{MatchOptions, Pattern};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::Value;

use crate::config::CustomRule;
use crate::fs_safety::{EntryKind, Identity, Listing, is_git_metadata, same_name};
use crate::policy::{self, Policy, Refusal};
use crate::rules::{self, RuleMatch, has_extension};
use crate::technology::Technology;

/// A detected project root.
#[derive(Debug, Clone, Default)]
pub struct Project {
    pub path: PathBuf,
    /// Marker file names with the technology each one indicates.
    pub markers: Vec<(Technology, String)>,
    /// Indexes of custom rules activated in this root.
    pub custom_rules: Vec<usize>,
    /// Build directories named by CMake presets, with the preset name.
    pub preset_dirs: Vec<(PathBuf, String)>,
    /// Effective cleanup and backup policy.
    pub policy: Policy,
}

impl Project {
    pub fn has(&self, technology: Technology) -> bool {
        self.markers.iter().any(|(t, _)| *t == technology)
    }

    pub fn markers_for(&self, technology: Technology) -> Vec<String> {
        self.markers.iter().filter(|(t, _)| *t == technology).map(|(_, m)| m.clone()).collect()
    }

    /// Sorted, unique technologies.
    pub fn technologies(&self) -> Vec<Technology> {
        let mut technologies: Vec<_> = self.markers.iter().map(|(t, _)| *t).collect();
        technologies.sort_unstable();
        technologies.dedup();
        technologies
    }
}

/// A directory on the path from the scan root to the directory being visited.
#[derive(Debug)]
pub struct Frame<'a> {
    pub listing: &'a Listing,
    pub project: Option<Arc<Project>>,
    pub parent: Option<&'a Frame<'a>>,
}

impl Frame<'_> {
    /// Enclosing projects, nearest first.
    pub fn projects(&self) -> impl Iterator<Item = &Arc<Project>> {
        std::iter::successors(Some(self), |frame| frame.parent)
            .filter_map(|frame| frame.project.as_ref())
    }
}

/// A confirmed, safe and selected artifact directory with its measurements.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    /// Identity at scan time, compared again before removal.
    pub identity: Identity,
    /// Every matching rule.
    pub matches: Vec<RuleMatch>,
    /// Index into `matches` of the most specific selected rule.
    pub primary: usize,
    pub bytes: u64,
    pub files: u64,
    /// Every detected project enclosing the candidate, nearest first.
    pub projects: Vec<Arc<Project>>,
    /// Why project policies forbid removing it, if they do.
    pub cleanup_refusal: Option<Refusal>,
    /// Why project policies keep it in backups, if they do.
    pub exclusion_refusal: Option<Refusal>,
}

impl Candidate {
    /// The most specific selected rule match.
    pub fn primary(&self) -> &RuleMatch {
        &self.matches[self.primary]
    }

    /// The project whose own policy decides whether this candidate may be removed.
    pub fn owner(&self) -> &Project {
        &self.primary().owner
    }

    /// What has to hold for this candidate to be removed later.
    pub fn expected(&self) -> Expected {
        let primary = self.primary();
        Expected {
            path: self.path.clone(),
            project: primary.owner.path.clone(),
            technology: primary.technology,
            artifact: primary.artifact.clone(),
            identity: self.identity,
        }
    }
}

/// A previously found candidate that has to be verified before it is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub path: PathBuf,
    pub project: PathBuf,
    pub technology: Technology,
    pub artifact: String,
    pub identity: Identity,
}

/// A path that was left out or left alone on purpose, or a problem met during the scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub path: PathBuf,
    pub category: Category,
    pub message: String,
}

/// Machine-readable reason for a [`Note`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// Something could not be read, so results are incomplete.
    Access,
    /// A manifest is malformed; rules that need it are disabled for that project.
    Manifest,
    /// A command-line selection had no effect.
    Selection,
    GitMetadata,
    Link,
    Excluded,
    FilesystemBoundary,
    /// A Windows reparse point that is neither a symbolic link nor a junction.
    ReparsePoint,
    /// An artifact that must not be removed because of what it contains.
    Protected,
    /// A rule almost matched.
    Ambiguous,
    /// A project policy file is invalid or unreadable, or is not in a project root.
    Policy,
}

/// Restricts which artifacts become candidates. Empty lists select everything.
#[derive(Debug, Default)]
pub struct Selection {
    pub languages: Vec<Technology>,
    pub projects: Vec<PathBuf>,
    /// Technologies whose built-in rules are switched off.
    pub disabled: Vec<Technology>,
}

impl Selection {
    fn selects(&self, found: &RuleMatch) -> bool {
        (found.custom || !self.disabled.contains(&found.technology))
            && (self.languages.is_empty() || self.languages.contains(&found.technology))
            && self.covers(&found.owner)
    }

    /// Whether the project is a selected project or nested below one.
    fn covers(&self, project: &Project) -> bool {
        self.projects.is_empty() || self.projects.iter().any(|root| project.path.starts_with(root))
    }

    /// Whether a project belongs in filtered project lists.
    pub fn includes(&self, project: &Project) -> bool {
        (self.languages.is_empty() || self.languages.iter().any(|t| project.has(*t)))
            && self.covers(project)
    }
}

/// Live counters for progress display.
#[derive(Debug, Default)]
pub struct Progress {
    pub directories: AtomicU64,
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}

/// Aggregate measurements of a subtree.
#[derive(Debug, Default)]
pub struct Subtree {
    pub bytes: u64,
    pub files: u64,
    pub directories: u64,
    links: u64,
    /// The first thing found that forbids removing an enclosing candidate.
    hazard: Option<(PathBuf, &'static str)>,
}

impl Subtree {
    fn merge(mut self, other: Self) -> Self {
        self.bytes += other.bytes;
        self.files += other.files;
        self.directories += other.directories;
        self.links += other.links;
        self.hazard = self.hazard.or(other.hazard);
        self
    }

    fn flag(&mut self, path: PathBuf, reason: &'static str) {
        self.hazard.get_or_insert((path, reason));
    }
}

/// Everything found by a walk, in no particular order.
#[derive(Debug, Default)]
pub struct Findings {
    pub projects: Vec<Arc<Project>>,
    pub candidates: Vec<Candidate>,
    pub issues: Vec<Note>,
    pub skipped: Vec<Note>,
}

/// How the walker treats the directory it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    /// User content: projects are discovered here.
    Source,
    /// Generated content that is not selected: no discovery, but selected rules of enclosing
    /// projects still apply, so filters take effect before overlaps are collapsed.
    Artifact,
    /// Inside a selected candidate: only measured.
    Candidate,
}

/// Explicitly excluded paths, indexed by parent directory for cheap lookup.
#[derive(Debug, Default)]
pub struct Exclusions(HashMap<PathBuf, Vec<OsString>>);

impl Exclusions {
    pub fn insert(&mut self, path: &Path) {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            self.0.entry(parent.to_path_buf()).or_default().push(name.to_owned());
        }
    }

    fn names_in(&self, directory: &Path) -> &[OsString] {
        self.0.get(directory).map_or(&[], Vec::as_slice)
    }
}

/// Inputs and shared state of a walk.
#[derive(Debug)]
pub struct Walker<'a> {
    pub root: &'a Path,
    pub root_device: u64,
    pub custom_rules: &'a [CustomRule],
    pub selection: &'a Selection,
    pub excluded: &'a Exclusions,
    /// When unset, artifacts are pruned and file sizes are not read.
    pub measure: bool,
    pub progress: &'a Progress,
    pub findings: Mutex<Findings>,
}

impl Walker<'_> {
    /// Walks the whole root. Runs on the current rayon pool.
    pub fn walk(&self) -> Subtree {
        self.visit(self.root.to_path_buf(), None, Region::Source)
    }

    fn visit(&self, path: PathBuf, parent: Option<&Frame<'_>>, outer: Region) -> Subtree {
        let listing = match Listing::read(&path, self.measure) {
            Ok(listing) => listing,
            Err(error) => {
                let mut tree = Subtree::default();
                self.access_issue(&path, &error);
                tree.flag(path, "cannot be read");
                return tree;
            }
        };
        let (region, matches) = match parent {
            Some(parent) if outer != Region::Candidate => {
                self.classify(&path, &listing, parent, outer)
            }
            _ => (outer, Vec::new()),
        };
        if region != Region::Source && !self.measure {
            return Subtree { directories: 1, ..Subtree::default() };
        }

        // Taken before the contents are inspected, so a later replacement cannot go unnoticed.
        let identity = (region != outer).then(|| Identity::of(&path));
        let project =
            (region == Region::Source).then(|| self.detect(&path, &listing, parent)).flatten();
        if region == Region::Source && project.is_none() && has_policy_file(&listing) {
            let message =
                format!("ignored: {} only applies in a detected project root", policy::FILE_NAME);
            self.skip(path.join(policy::FILE_NAME), Category::Policy, message);
        }
        let (tree, children) = self.inspect_entries(&path, &listing, region);
        self.progress.directories.fetch_add(1, Ordering::Relaxed);
        self.progress.files.fetch_add(tree.files, Ordering::Relaxed);
        self.progress.bytes.fetch_add(tree.bytes, Ordering::Relaxed);

        let frame = Frame { listing: &listing, project, parent };
        let below = children
            .into_par_iter()
            .map(|name| self.visit(path.join(name), Some(&frame), region))
            .reduce(Subtree::default, Subtree::merge);
        let tree = tree.merge(below);

        if let Some(identity) = identity {
            let projects = parent.map(|p| p.projects().cloned().collect()).unwrap_or_default();
            self.finish_artifact(path, identity, region, matches, projects, &tree);
        }
        tree
    }

    /// Examines a single directory below the root exactly as a full walk would, by replaying the
    /// decisions made in each of its ancestors. Returns false if it can no longer be reached.
    pub fn revisit(&self, target: &Path) -> io::Result<bool> {
        let Ok(relative) = target.strip_prefix(self.root) else { return Ok(false) };
        let names: Vec<&OsStr> = relative.iter().collect();
        self.follow(self.root.to_path_buf(), &names, None, Region::Source)
    }

    fn follow(
        &self,
        path: PathBuf,
        names: &[&OsStr],
        parent: Option<&Frame<'_>>,
        outer: Region,
    ) -> io::Result<bool> {
        let Some((next, rest)) = names.split_first() else {
            self.visit(path, parent, outer);
            return Ok(true);
        };
        let listing = Listing::read(&path, false)?;
        let region = match parent {
            Some(parent) => self.classify(&path, &listing, parent, outer).0,
            None => outer,
        };
        let is_open = listing.entries.iter().any(|entry| {
            entry.name == *next && entry.kind == EntryKind::Dir && entry.device == self.root_device
        });
        let is_blocked = region == Region::Candidate
            || is_git_metadata(next)
            || self.excluded.names_in(&path).iter().any(|name| name == next);
        if !is_open || is_blocked {
            return Ok(false);
        }
        let project =
            (region == Region::Source).then(|| self.detect(&path, &listing, parent)).flatten();
        let frame = Frame { listing: &listing, project, parent };
        self.follow(path.join(next), rest, Some(&frame), region)
    }

    /// Decides how a directory is treated, recording near misses.
    fn classify(
        &self,
        path: &Path,
        listing: &Listing,
        parent: &Frame<'_>,
        outer: Region,
    ) -> (Region, Vec<RuleMatch>) {
        let found = rules::classify(path, listing, parent, self.custom_rules);
        let own_marker = rules::own_project_marker(listing, &found.matches);
        if !found.matches.is_empty() && own_marker.is_none() {
            return if found.matches.iter().any(|m| self.selection.selects(m)) {
                (Region::Candidate, found.matches)
            } else {
                (Region::Artifact, Vec::new())
            };
        }
        if outer != Region::Source {
            return (outer, Vec::new());
        }

        let generated = rules::is_generated_tree(path, listing);
        let mut reasons = found.near_misses;
        match own_marker.filter(|_| !found.matches.is_empty()) {
            Some(marker) => reasons.push(format!("is itself a project root ({marker})")),
            None if reasons.is_empty() => reasons.extend(generated.map(str::to_owned)),
            None => {}
        }
        if !reasons.is_empty() {
            self.skip(path.to_path_buf(), Category::Ambiguous, reasons.join("; "));
        }
        let region = if generated.is_some() { Region::Artifact } else { Region::Source };
        (region, Vec::new())
    }

    /// Measures files and returns the subdirectories to visit.
    fn inspect_entries(
        &self,
        path: &Path,
        listing: &Listing,
        region: Region,
    ) -> (Subtree, Vec<OsString>) {
        let mut tree = Subtree { directories: 1, ..Subtree::default() };
        let mut children = Vec::new();
        let mut boundaries = Vec::new();
        for (path, error) in &listing.errors {
            self.access_issue(path, error);
            tree.flag(path.clone(), "cannot be read");
        }
        let excluded = self.excluded.names_in(path);
        // Links inside artifacts are summarized once per artifact; package managers create many.
        let note = |name: &OsStr, category, message: &str| {
            if region == Region::Source {
                self.skip(path.join(name), category, message.to_owned());
            }
        };
        for entry in &listing.entries {
            if region != Region::Source && is_policy_name(&entry.name) {
                // A project that discovery cannot see inside an artifact states its own policy.
                tree.flag(path.join(&entry.name), "is a project policy file");
            }
            if is_git_metadata(&entry.name) {
                note(&entry.name, Category::GitMetadata, "Git metadata is never inspected");
                tree.flag(path.join(&entry.name), "is Git metadata");
            } else if excluded.contains(&entry.name) {
                self.skip(path.join(&entry.name), Category::Excluded, "explicitly excluded".into());
                tree.flag(path.join(&entry.name), "is explicitly excluded");
            } else {
                match entry.kind {
                    EntryKind::File => {
                        tree.files += 1;
                        tree.bytes += entry.len;
                    }
                    EntryKind::Link => {
                        tree.links += 1;
                        note(&entry.name, Category::Link, "link or reparse point, not followed");
                    }
                    EntryKind::UnknownReparse => {
                        let path = path.join(&entry.name);
                        let message = "unknown reparse point type, not inspected".to_owned();
                        self.skip(path.clone(), Category::ReparsePoint, message);
                        tree.flag(path, "is an unknown reparse point");
                    }
                    EntryKind::MountPoint => boundaries.push(path.join(&entry.name)),
                    EntryKind::Dir if entry.device != self.root_device => {
                        boundaries.push(path.join(&entry.name));
                    }
                    EntryKind::Dir => children.push(entry.name.clone()),
                    EntryKind::Other => {}
                }
            }
        }
        for path in boundaries {
            let message = "mount point of another filesystem".to_owned();
            self.skip(path.clone(), Category::FilesystemBoundary, message);
            tree.flag(path, "is on another filesystem");
        }
        (tree, children)
    }

    /// Records a candidate, or explains why a recognized artifact must be left alone.
    fn finish_artifact(
        &self,
        path: PathBuf,
        identity: io::Result<Identity>,
        region: Region,
        mut matches: Vec<RuleMatch>,
        projects: Vec<Arc<Project>>,
        tree: &Subtree,
    ) {
        if tree.links > 0 {
            let message = format!("contains {} link(s), not followed or measured", tree.links);
            self.skip(path.clone(), Category::Link, message);
        }
        if region != Region::Candidate {
            return;
        }
        if let Some((hazard, reason)) = &tree.hazard {
            let message = match hazard.strip_prefix(&path) {
                Ok(inner) if !inner.as_os_str().is_empty() => {
                    format!("not a candidate: '{}' inside it {reason}", inner.display())
                }
                _ => format!("not a candidate: {reason}"),
            };
            self.skip(path, Category::Protected, message);
            return;
        }
        let identity = match identity {
            Ok(identity) => identity,
            Err(error) => return self.access_issue(&path, &error),
        };
        matches.sort_by_key(RuleMatch::precedence);
        let primary = matches.iter().position(|m| self.selection.selects(m)).unwrap_or(0);
        let (bytes, files) = (tree.bytes, tree.files);
        let owner = &matches[primary].owner;
        let cleanup_refusal = policy::cleanup_refusal(owner);
        let exclusion_refusal = policy::exclusion_refusal(policy::scope(&projects, owner));
        let candidate = Candidate {
            path,
            identity,
            matches,
            primary,
            bytes,
            files,
            projects,
            cleanup_refusal,
            exclusion_refusal,
        };
        self.record(|findings| findings.candidates.push(candidate));
    }

    fn detect(
        &self,
        path: &Path,
        listing: &Listing,
        parent: Option<&Frame<'_>>,
    ) -> Option<Arc<Project>> {
        let mut project = Project {
            path: path.to_path_buf(),
            markers: project_markers(listing),
            ..Project::default()
        };
        self.detect_frameworks(&mut project, listing);
        // An out-of-source build whose sources are elsewhere, or have moved, still needs an owner.
        // Builds below a CMake project already belong to that project.
        let mut enclosing = parent.into_iter().flat_map(Frame::projects);
        if !rules::is_cmake_project(&project) && !enclosing.any(|p| rules::is_cmake_project(p)) {
            for dir in listing.dirs() {
                if rules::looks_like_cmake_build_root(&path.join(dir)) {
                    project.markers.push((Technology::Cpp, rules::cmake_build_marker(dir)));
                }
            }
        }
        if listing.has_file("CMakePresets.json")
            && let Some(presets) = self.read_json(&path.join("CMakePresets.json"))
        {
            project.preset_dirs = preset_build_dirs(path, &presets);
        }
        for (index, rule) in self.custom_rules.iter().enumerate() {
            let found = listing.files().find(|f| rule.markers.iter().any(|m| glob_matches(m, f)));
            if let Some(marker) = found {
                project.custom_rules.push(index);
                let marker = (rule.language, marker.to_owned());
                if !project.markers.contains(&marker) {
                    project.markers.push(marker);
                }
            }
        }
        if project.markers.is_empty() {
            return None;
        }
        let local =
            if has_policy_file(listing) { policy::read(path) } else { policy::Local::Missing };
        if let policy::Local::Invalid(error) = &local {
            let message = format!("policy grants nothing and keeps artifacts in backups: {error}");
            self.issue(&path.join(policy::FILE_NAME), Category::Policy, message);
        }
        let enclosing = parent.into_iter().flat_map(Frame::projects).map(|project| &**project);
        project.policy = Policy::resolve(local, enclosing);
        let project = Arc::new(project);
        self.record(|findings| findings.projects.push(Arc::clone(&project)));
        Some(project)
    }

    fn detect_frameworks(&self, project: &mut Project, listing: &Listing) {
        if !listing.has_file("package.json") {
            return;
        }
        let manifest = self.read_json(&project.path.join("package.json"));
        let declares = |package: &str| {
            ["dependencies", "devDependencies"].iter().any(|table| {
                let table = manifest.as_ref().and_then(|manifest| manifest.get(table));
                table.and_then(|table| table.get(package)).is_some()
            })
        };
        for (technology, package, config) in [
            (Technology::NextJs, "next", "next.config."),
            (Technology::Nuxt, "nuxt", "nuxt.config."),
        ] {
            let config = listing.files().find(|file| file.starts_with(config));
            let marker = config.or_else(|| declares(package).then_some("package.json"));
            if let Some(marker) = marker {
                project.markers.push((technology, marker.to_owned()));
            }
        }
    }

    /// Reads a JSON manifest. Failures are reported and disable only the rules that need it.
    fn read_json(&self, path: &Path) -> Option<Value> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.access_issue(path, &error);
                return None;
            }
        };
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        match serde_json::from_slice(text) {
            Ok(value) => Some(value),
            Err(error) => {
                let message = format!("malformed manifest, dependent rules disabled: {error}");
                self.issue(path, Category::Manifest, message);
                None
            }
        }
    }

    fn access_issue(&self, path: &Path, error: &io::Error) {
        self.issue(path, Category::Access, error.to_string());
    }

    fn issue(&self, path: &Path, category: Category, message: String) {
        let note = Note { path: path.to_path_buf(), category, message };
        self.record(|findings| findings.issues.push(note));
    }

    fn skip(&self, path: PathBuf, category: Category, message: String) {
        self.record(|findings| findings.skipped.push(Note { path, category, message }));
    }

    fn record(&self, update: impl FnOnce(&mut Findings)) {
        update(&mut self.findings.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// Whether a directory has an entry that could be a policy file, of any type and letter case.
fn has_policy_file(listing: &Listing) -> bool {
    listing.entries.iter().any(|entry| is_policy_name(&entry.name))
}

fn is_policy_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| same_name(name, policy::FILE_NAME))
}

/// Built-in project markers among a directory's files, sorted by technology.
pub fn project_markers(listing: &Listing) -> Vec<(Technology, String)> {
    // CMake generates Makefiles and Visual Studio projects into its build directories.
    let generated = rules::is_cmake_build_root(listing);
    let mut markers: Vec<_> = listing
        .files()
        .filter_map(|file| Some((marker_technology(file)?, file.to_owned())))
        .filter(|(technology, _)| {
            !(generated && matches!(technology, Technology::Cpp | Technology::DotNet))
        })
        .collect();
    markers.sort();
    markers
}

fn marker_technology(file: &str) -> Option<Technology> {
    use Technology as T;
    const NAMES: &[(&str, Technology)] = &[
        ("Cargo.toml", T::Rust),
        ("package.json", T::JavaScript),
        ("CMakeLists.txt", T::Cpp),
        ("CMakePresets.json", T::Cpp),
        ("Makefile", T::Cpp),
        ("makefile", T::Cpp),
        (".vcpkg-root", T::Cpp),
        ("emsdk_manifest.json", T::Cpp),
        ("pom.xml", T::Maven),
        ("build.gradle", T::Gradle),
        ("build.gradle.kts", T::Gradle),
        ("settings.gradle", T::Gradle),
        ("settings.gradle.kts", T::Gradle),
        ("pyproject.toml", T::Python),
        ("setup.py", T::Python),
        ("setup.cfg", T::Python),
        ("requirements.txt", T::Python),
        ("Pipfile", T::Python),
        ("go.mod", T::Go),
        ("go.work", T::Go),
        ("pubspec.yaml", T::Dart),
        ("mix.exs", T::Elixir),
        ("stack.yaml", T::Haskell),
        ("cabal.project", T::Haskell),
        ("build.zig", T::Zig),
        ("build.zig.zon", T::Zig),
        ("gleam.toml", T::Gleam),
    ];
    if let Some((_, technology)) = NAMES.iter().find(|(name, _)| same_name(file, name)) {
        return Some(*technology);
    }
    if has_extension(file, &["csproj", "fsproj", "vbproj", "sln", "slnx"]) {
        Some(T::DotNet)
    } else if has_extension(file, &["vcxproj"]) {
        Some(T::Cpp)
    } else if has_extension(file, &["cabal"]) {
        Some(T::Haskell)
    } else {
        None
    }
}

fn glob_matches(pattern: &str, file: &str) -> bool {
    let options = MatchOptions { case_sensitive: !cfg!(windows), ..MatchOptions::new() };
    // Patterns were validated when the configuration was loaded.
    Pattern::new(pattern).is_ok_and(|pattern| pattern.matches_with(file, options))
}

/// Resolves `binaryDir` of configure presets when it only uses statically known macros.
fn preset_build_dirs(root: &Path, presets: &Value) -> Vec<(PathBuf, String)> {
    let Some(presets) = presets.get("configurePresets").and_then(Value::as_array) else {
        return Vec::new();
    };
    let resolve = |preset: &Value| {
        let name = preset.get("name")?.as_str()?;
        let template = inherited_binary_dir(presets, preset, 0)?;
        let relative = match template.strip_prefix("${sourceDir}") {
            Some(rest) => rest.trim_start_matches(['/', '\\']),
            None => template,
        }
        .replace("${presetName}", name);
        if relative.contains('$') {
            return None;
        }
        // Absolute paths and parent traversal are not project-local.
        let mut path = root.to_path_buf();
        for component in Path::new(&relative).components() {
            match component {
                Component::Normal(part) => path.push(part),
                Component::CurDir => {}
                _ => return None,
            }
        }
        (path != root).then(|| (path, name.to_owned()))
    };
    presets.iter().filter_map(resolve).collect()
}

fn inherited_binary_dir<'a>(
    presets: &'a [Value],
    preset: &'a Value,
    depth: usize,
) -> Option<&'a str> {
    const MAX_INHERITANCE: usize = 8;
    if let Some(dir) = preset.get("binaryDir") {
        return dir.as_str();
    }
    if depth == MAX_INHERITANCE {
        return None;
    }
    let parents: Vec<&str> = match preset.get("inherits")? {
        Value::String(name) => vec![name],
        Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
        _ => return None,
    };
    parents.into_iter().find_map(|parent| {
        let is_parent = |p: &&Value| p.get("name").and_then(Value::as_str) == Some(parent);
        inherited_binary_dir(presets, presets.iter().find(is_parent)?, depth + 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn presets_resolve_inherited_local_directories_only() {
        let presets = json!({"configurePresets": [
            {"name": "base", "binaryDir": "${sourceDir}/out/${presetName}"},
            {"name": "debug", "inherits": ["base"]},
            {"name": "env", "binaryDir": "$env{BUILD}/x"},
            {"name": "outside", "binaryDir": "${sourceDir}/../build"},
            {"name": "loop", "inherits": "loop"}
        ]});
        let root = Path::new("root");
        let expected = |name: &str| (root.join("out").join(name), name.to_owned());
        assert_eq!(preset_build_dirs(root, &presets), [expected("base"), expected("debug")]);
    }
}
