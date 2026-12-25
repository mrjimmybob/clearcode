//! Cleanup through the build tools' own clean commands.
//!
//! These commands can run project-defined code, so this is for trusted projects only. Each command
//! is an argument array built from validated paths, never a shell string.
//!
//! The command line only shows these plans. [`run_all`] is kept for when commands can be isolated:
//! a build tool is not confined to the directories that clearcode validated.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Result;

use crate::cleanup::{Outcome, Status, measure};
use crate::discovery::{Candidate, Category, Note, Project};
use crate::fs_safety::{display_path, lexical_join, strip_verbatim};
use crate::policy;
use crate::rules::has_extension;
use crate::scan::{ScanResult, Scanner, Verification};
use crate::technology::Technology;

/// Diagnostic lines kept from a failed command.
const DIAGNOSTIC_LINES: usize = 20;

/// One program invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub program: &'static str,
    pub arguments: Vec<String>,
}

impl Invocation {
    fn new(program: &'static str, arguments: &[&str]) -> Self {
        Self { program, arguments: arguments.iter().map(|&a| a.to_owned()).collect() }
    }

    /// Rendering for people; never passed to a shell.
    pub fn display(&self) -> String {
        let quoted = self.arguments.iter().map(|argument| {
            if argument.contains(' ') { format!("\"{argument}\"") } else { argument.clone() }
        });
        std::iter::once(self.program.to_owned()).chain(quoted).collect::<Vec<_>>().join(" ")
    }
}

/// Commands for one project or build root, and the candidates they are expected to clean.
#[derive(Debug)]
pub struct Operation<'a> {
    pub technology: Technology,
    pub directory: String,
    pub invocations: Vec<Invocation>,
    pub candidates: Vec<&'a Candidate>,
    /// Subtree the commands are expected to stay within.
    scope: &'a Path,
}

/// Everything native cleanup would do.
#[derive(Debug, Default)]
pub struct Plan<'a> {
    pub operations: Vec<Operation<'a>>,
    /// Candidates without a usable native command, with the reason.
    pub unsupported: Vec<(&'a Candidate, String)>,
}

/// Result of running one operation.
#[derive(Debug)]
pub struct OperationOutcome {
    pub outcome: Outcome,
    /// Artifacts that still exist, with their size if it could be determined.
    pub remaining: Vec<(PathBuf, Option<u64>)>,
}

impl<'a> Plan<'a> {
    /// Plans native cleanup of the selected candidates without running anything.
    ///
    /// # Errors
    ///
    /// Fails if a path cannot be passed losslessly as text.
    pub fn new(result: &'a ScanResult) -> Result<Self> {
        let mut plan = Self::default();
        for candidate in &result.candidates {
            if let Some(refusal) = &candidate.cleanup_refusal {
                plan.unsupported.push((candidate, format!("retained: {}", refusal.message)));
                continue;
            }
            let owner: &'a Project = &candidate.primary().owner;
            let planned = invocations(candidate, owner)?.and_then(|(invocations, scope)| {
                match obstacle(result, candidate, scope) {
                    Some(reason) => Err(reason),
                    None => Ok((invocations, scope)),
                }
            });
            let (invocations, scope) = match planned {
                Ok(planned) => planned,
                Err(reason) => {
                    plan.unsupported.push((candidate, reason));
                    continue;
                }
            };
            let directory = display_path(&owner.path)?;
            let technology = candidate.primary().technology;
            let same = plan.operations.iter_mut().find(|operation| {
                operation.technology == technology
                    && operation.directory == directory
                    && operation.invocations == invocations
            });
            match same {
                Some(operation) => operation.candidates.push(candidate),
                None => plan.operations.push(Operation {
                    technology,
                    directory,
                    invocations,
                    candidates: vec![candidate],
                    scope,
                }),
            }
        }
        Ok(plan)
    }
}

/// Commands with the subtree they affect, or why native cleanup does not apply.
type Planned<'a> = Result<(Vec<Invocation>, &'a Path), String>;

fn invocations<'a>(candidate: &'a Candidate, owner: &'a Project) -> Result<Planned<'a>> {
    let found = candidate.primary();
    let path = display_path(&candidate.path)?;
    let project = owner.path.as_path();
    Ok(match (found.technology, found.artifact.as_str()) {
        _ if found.custom => Err(unsupported()),
        (Technology::DotNet, "bin" | "obj") => {
            let mut commands = Vec::new();
            for file in owner.markers_for(Technology::DotNet) {
                if has_extension(&file, &["csproj", "fsproj", "vbproj"]) {
                    let file = display_path(&project.join(file))?;
                    commands.push(Invocation::new("dotnet", &["clean", &file]));
                }
            }
            Ok((commands, project))
        }
        (Technology::Rust, "target") => {
            let manifest = display_path(&project.join("Cargo.toml"))?;
            let arguments = ["clean", "--manifest-path", &manifest, "--target-dir", &path];
            Ok((vec![Invocation::new("cargo", &arguments)], &candidate.path))
        }
        (Technology::Maven, "target") => Ok((vec![Invocation::new("mvn", &["clean"])], project)),
        (Technology::Gradle, "build") => Ok((vec![Invocation::new("gradle", &["clean"])], project)),
        (Technology::Cpp, "cmake-build") => check_cmake_cache(candidate, owner).map(|()| {
            let arguments = ["--build", &path, "--target", "clean"];
            (vec![Invocation::new("cmake", &arguments)], candidate.path.as_path())
        }),
        (Technology::Dart, _) if is_flutter(owner) => {
            Ok((vec![Invocation::new("flutter", &["clean"])], project))
        }
        _ => Err(unsupported()),
    })
}

fn unsupported() -> String {
    "native cleanup is not supported for this artifact; use --method direct".into()
}

/// Finds a reason not to run a command whose effects cover `scope`.
fn obstacle(result: &ScanResult, candidate: &Candidate, scope: &Path) -> Option<String> {
    let is_protected = |note: &&Note| {
        matches!(
            note.category,
            Category::Access
                | Category::Excluded
                | Category::FilesystemBoundary
                | Category::Protected
                | Category::ReparsePoint
        ) && note.path.starts_with(scope)
    };
    if let Some(note) = result.skipped.iter().chain(&result.issues).find(is_protected) {
        let path = note.path.strip_prefix(scope).unwrap_or(&note.path);
        return Some(format!("project contains a protected path: {}", path.display()));
    }
    let outside = output_outside(&result.root, candidate)?;
    Some(format!("configured output is outside the scan root: {outside}"))
}

/// A build tree that was copied or moved still refers to its original location, where its clean
/// target would delete files.
fn check_cmake_cache(candidate: &Candidate, owner: &Project) -> Result<(), String> {
    let cache = fs::read(candidate.path.join("CMakeCache.txt")).map_err(|e| e.to_string())?;
    let cache = String::from_utf8_lossy(&cache);
    let refers_to = |key: &str, expected: &Path| {
        let value = cache.lines().find_map(|line| line.strip_prefix(key)?.split_once('='));
        value.is_some_and(|(_, path)| {
            fs::canonicalize(path.trim()).is_ok_and(|path| path == expected)
        })
    };
    if !refers_to("CMAKE_CACHEFILE_DIR:", &candidate.path) {
        return Err("CMake cache was generated for another build directory".into());
    }
    if !refers_to("CMAKE_HOME_DIRECTORY:", &owner.path) {
        return Err("CMake cache was generated for another source directory".into());
    }
    Ok(())
}

fn is_flutter(owner: &Project) -> bool {
    fs::read_to_string(owner.path.join("pubspec.yaml")).is_ok_and(|text| {
        text.lines().any(|line| {
            line.split_once(':').is_some_and(|(key, value)| {
                key.trim() == "sdk" && value.trim().trim_matches(['"', '\'']) == "flutter"
            })
        })
    })
}

/// Looks for a literal output path outside the root in the project's build files. Values with
/// variables cannot be resolved statically and are covered by the general warning instead.
fn output_outside(root: &Path, candidate: &Candidate) -> Option<String> {
    const DOTNET: &[&str] = &[
        "OutputPath",
        "OutDir",
        "BaseOutputPath",
        "IntermediateOutputPath",
        "BaseIntermediateOutputPath",
        "ArtifactsPath",
    ];
    const MAVEN: &[&str] = &["directory", "outputDirectory", "testOutputDirectory"];
    let found = candidate.primary();
    let owner = &found.owner.path;
    let read =
        |path: PathBuf| fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).ok();

    let mut values = Vec::new();
    match found.technology {
        Technology::DotNet => {
            let files = found.owner.markers_for(Technology::DotNet).into_iter();
            let shared =
                owner.ancestors().take_while(|dir| dir.starts_with(root)).flat_map(|dir| {
                    ["Directory.Build.props", "Directory.Build.targets"].map(|name| dir.join(name))
                });
            for text in files.map(|file| owner.join(file)).chain(shared).filter_map(read) {
                values.extend(xml_values(&text, DOTNET));
            }
        }
        Technology::Maven => values = xml_values(&read(owner.join("pom.xml"))?, MAVEN),
        Technology::Gradle => {
            let files = ["build.gradle", "build.gradle.kts"].map(|file| owner.join(file));
            for text in files.into_iter().filter_map(read) {
                values.extend(gradle_build_dirs(&text));
            }
        }
        _ => {}
    }
    values.into_iter().find(|value| !value.contains('$') && is_outside(root, owner, value))
}

fn is_outside(root: &Path, base: &Path, value: &str) -> bool {
    // Compare without the verbatim prefix, which configured paths do not have.
    let plain = |path: &Path| {
        let text = strip_verbatim(&path.to_string_lossy());
        PathBuf::from(if cfg!(windows) { text.to_lowercase() } else { text })
    };
    let value = value.replace('\\', "/");
    let resolved = lexical_join(&plain(base), Path::new(&value));
    !plain(&resolved).starts_with(plain(root))
}

/// Text content of the named elements. Good enough for simple properties in build files.
fn xml_values(text: &str, tags: &[&str]) -> Vec<String> {
    let elements = text.split('<').skip(1).filter_map(|element| element.split_once('>'));
    elements
        .filter(|(tag, value)| {
            let name = tag.split_whitespace().next().unwrap_or_default();
            tags.iter().any(|tag| name.eq_ignore_ascii_case(tag)) && !value.trim().is_empty()
        })
        .map(|(_, value)| value.trim().to_owned())
        .collect()
}

/// Quoted strings on lines that configure Gradle's build directory.
fn gradle_build_dirs(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains("buildDir"))
        .flat_map(|line| line.split(['"', '\'']).skip(1).step_by(2))
        .map(str::to_owned)
        .collect()
}

/// Runs operations one at a time, in plan order, with programs from `search_path`.
///
/// Not used by the command line. This can run arbitrary project code without confinement.
pub fn run_all(
    scanner: &Scanner<'_>,
    plan: &Plan<'_>,
    search_path: &OsStr,
) -> Vec<OperationOutcome> {
    plan.operations.iter().map(|operation| run_one(scanner, operation, search_path)).collect()
}

fn run_one(
    scanner: &Scanner<'_>,
    operation: &Operation<'_>,
    search_path: &OsStr,
) -> OperationOutcome {
    let finish = |status, messages| OperationOutcome {
        outcome: Outcome::new(operation.scope, status, messages),
        remaining: Vec::new(),
    };
    // Cleaning a parent module may already have cleaned this one.
    let mut current = Vec::new();
    for candidate in &operation.candidates {
        match scanner.pool().install(|| scanner.verify(&candidate.expected())) {
            Verification::Confirmed(candidate) => current.push(candidate),
            Verification::Gone => {}
            Verification::Changed(reason) => {
                let path = strip_verbatim(&candidate.path.to_string_lossy());
                return finish(Status::Skipped, vec![format!("{path} {reason}")]);
            }
        }
    }
    if current.is_empty() {
        return finish(Status::AlreadyGone, Vec::new());
    }
    // The same mandatory permission check as direct removal, right before anything runs.
    for candidate in &current {
        if let Err(reason) = policy::confirm_cleanup(candidate.owner()) {
            let path = strip_verbatim(&candidate.path.to_string_lossy());
            return finish(Status::Skipped, vec![format!("{path}: {reason}")]);
        }
    }

    let mut status = Status::Done;
    let mut messages = Vec::new();
    for invocation in &operation.invocations {
        match run(invocation, &operation.directory, search_path) {
            Ok(output) if !output.is_empty() => messages.push(output),
            Ok(_) => {}
            Err(error) => {
                status = Status::Failed;
                messages.push(format!("{}: {error}", invocation.display()));
                break;
            }
        }
    }

    let mut result = finish(status, messages);
    let mut reclaimed = Some(0);
    for candidate in current {
        let left = measure(&candidate.path).ok();
        reclaimed =
            reclaimed.zip(left).map(|(sum, left)| sum + candidate.bytes.saturating_sub(left));
        if candidate.path.symlink_metadata().is_ok() {
            result.remaining.push((candidate.path, left));
        }
    }
    result.outcome.reclaimed = reclaimed;
    result
}

/// Runs a command, returning its output, or a description of the failure.
fn run(invocation: &Invocation, directory: &str, search_path: &OsStr) -> Result<String, String> {
    let program = find_program(invocation.program, search_path)
        .ok_or_else(|| format!("'{}' was not found in PATH", invocation.program))?;
    let output = Command::new(program)
        .args(&invocation.arguments)
        .current_dir(directory)
        .stdin(Stdio::null())
        // A toolchain file must not make the rustup proxy download a toolchain.
        .env("RUSTUP_AUTO_INSTALL", "0")
        .output()
        .map_err(|error| format!("could not be started: {error}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let text = text.trim();
    if output.status.success() {
        return Ok(text.to_owned());
    }
    let lines: Vec<_> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(DIAGNOSTIC_LINES)..].join("\n");
    Err(format!("{}\n{tail}", output.status))
}

/// Finds an installed program in the absolute directories of a search path.
///
/// Searching explicitly finds `.cmd` and `.bat` launchers on Windows, as used by Maven, Gradle and
/// Flutter, and never picks up a program from the current directory.
fn find_program(name: &str, search_path: &OsStr) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|extension| format!("{name}.{extension}")).collect()
    } else {
        vec![name.to_owned()]
    };
    env::split_paths(search_path).filter(|directory| directory.is_absolute()).find_map(
        |directory| names.iter().map(|name| directory.join(name)).find(|file| is_executable(file)),
    )
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_output_paths_are_extracted() {
        let xml = "<a><OutputPath Condition=\"x\">..\\out\\</OutputPath><OutDir/><B>x</B></a>";
        assert_eq!(xml_values(xml, &["outputpath", "OutDir"]), ["..\\out\\"]);
        let gradle = "buildDir = file('../out')\nlayout.buildDirectory = file(\"b/c\")\nx = '/y'";
        assert_eq!(gradle_build_dirs(gradle), ["../out", "b/c"]);
    }

    #[test]
    fn outside_paths_are_recognized() -> std::io::Result<()> {
        let root = fs::canonicalize(env::temp_dir())?;
        let base = root.join("a").join("b");
        assert!(!is_outside(&root, &base, "bin\\x"));
        assert!(!is_outside(&root, &base, "../../c"));
        assert!(is_outside(&root, &base, "..\\..\\..\\c"));
        assert!(is_outside(&root, &base, "/elsewhere"));
        assert!(!is_outside(&root, &base, &strip_verbatim(&base.to_string_lossy())));
        Ok(())
    }
}
