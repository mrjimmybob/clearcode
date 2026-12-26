//! Built-in and custom artifact classification.
//!
//! A directory is classified from three things: its name, the project that could own it, and
//! evidence inside it. Most evidence comes from the listing the walker already has; a few rules
//! probe a small, bounded number of subdirectories.

use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;

use crate::config::CustomRule;
use crate::discovery::{Frame, Project, project_markers};
use crate::fs_safety::{Listing, same_name};
use crate::technology::Technology;

/// Upper bound on directories read while looking for evidence in one candidate.
const PROBE_BUDGET: usize = 200;

/// A rule that recognized a directory as an artifact of `owner`.
#[derive(Debug, Clone)]
pub struct RuleMatch {
    pub technology: Technology,
    pub owner: Arc<Project>,
    /// Stable artifact name used for grouping.
    pub artifact: String,
    pub reasons: Vec<String>,
    /// Whether the match comes from a user-defined rule.
    pub custom: bool,
}

impl RuleMatch {
    /// Sort key that puts the most specific rule first, with a stable tie-break.
    pub fn precedence(&self) -> (u8, Technology) {
        let rank = match self.technology {
            _ if self.custom => 0,
            Technology::NextJs | Technology::Nuxt => 1,
            _ => 2,
        };
        (rank, self.technology)
    }
}

/// The result of classifying one directory.
#[derive(Debug, Default)]
pub struct Classification {
    pub matches: Vec<RuleMatch>,
    /// Explanations for rules that almost matched.
    pub near_misses: Vec<String>,
}

/// Outcome of one evidence check: a description of the evidence, or of what is missing.
type Evidence = Result<String, &'static str>;

/// Classifies `path` using the projects found in its parent directories.
pub fn classify(
    path: &Path,
    listing: &Listing,
    parent: &Frame<'_>,
    custom_rules: &[CustomRule],
) -> Classification {
    let mut result = Classification::default();
    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        Classifier { path, listing, parent, result: &mut result }.built_in(name);
        for project in parent.projects() {
            for &index in &project.custom_rules {
                match_custom(path, project, &custom_rules[index], &mut result);
            }
        }
    }
    result
}

/// Whether the directory holds third-party or generated content even without an owning project,
/// so manifests inside must not be mistaken for user projects.
pub fn is_generated_tree(path: &Path, listing: &Listing) -> Option<&'static str> {
    let is_node_modules = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| same_name(name, "node_modules"));
    if is_node_modules {
        Some("node_modules without an adjacent package.json")
    } else if listing.has_file("pyvenv.cfg") {
        Some("virtual environment not matched to a Python project")
    } else if is_cmake_build_root(listing) {
        Some("CMake build directory without a CMake project above it")
    } else {
        None
    }
}

/// A CMake build tree that is not also the source directory of an in-source build.
pub fn is_cmake_build_root(listing: &Listing) -> bool {
    listing.has_file("CMakeCache.txt")
        && listing.has_dir("CMakeFiles")
        && !listing.has_file("CMakeLists.txt")
}

/// Marker of a directory that holds an out-of-source CMake build tree, for example
/// `build/CMakeCache.txt`. Such a directory is a C/C++ project even if its sources have moved.
pub fn cmake_build_marker(dir: &str) -> String {
    format!("{dir}/{CMAKE_CACHE}")
}

/// Checks only what can be seen without listing the directory; classification of the build
/// directory itself still requires the full build root layout.
pub fn looks_like_cmake_build_root(path: &Path) -> bool {
    let is = |name: &str, dir: bool| {
        path.join(name).symlink_metadata().is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() })
    };
    is(CMAKE_CACHE, false)
        && is("CMakeFiles", true)
        && path.join("CMakeLists.txt").symlink_metadata().is_err()
}

/// Whether CMake builds below the project belong to it.
pub fn is_cmake_project(project: &Project) -> bool {
    project.markers_for(Technology::Cpp).iter().any(|marker| {
        same_name(marker, "CMakeLists.txt")
            || same_name(marker, "CMakePresets.json")
            || marker.ends_with(&format!("/{CMAKE_CACHE}"))
    })
}

const CMAKE_CACHE: &str = "CMakeCache.txt";
/// Marks the root of a vcpkg checkout.
const VCPKG_ROOT: &str = ".vcpkg-root";
/// Marks the root of an Emscripten SDK checkout.
const EMSDK_MANIFEST: &str = "emsdk_manifest.json";
/// Written by `emsdk install` into each component it installs.
const EMSDK_VERSION: &str = ".emsdk_version";

fn has_marker(project: &Project, marker: &str) -> bool {
    project.markers.iter().any(|(_, found)| same_name(found, marker))
}

fn is_archive(file: &str) -> bool {
    has_extension(file, &["zip", "7z", "gz", "tgz", "xz", "bz2", "zst", "tar", "msi"])
}

/// Returns an unexpected project marker, meaning the directory is itself a project root.
pub fn own_project_marker(listing: &Listing, matches: &[RuleMatch]) -> Option<String> {
    // Next.js writes its own package.json into `.next`.
    let is_next = matches.iter().any(|m| m.technology == Technology::NextJs && !m.custom);
    project_markers(listing)
        .into_iter()
        .map(|(_, marker)| marker)
        .find(|marker| !(is_next && same_name(marker, "package.json")))
}

struct Classifier<'a> {
    path: &'a Path,
    listing: &'a Listing,
    parent: &'a Frame<'a>,
    result: &'a mut Classification,
}

impl Classifier<'_> {
    fn built_in(&mut self, name: &str) {
        use Technology as T;
        let listing = self.listing;
        let is = |expected: &str| same_name(name, expected);

        if is("obj") {
            self.local(T::DotNet, "obj", |c| c.dotnet_obj());
        } else if is("bin") {
            self.local(T::DotNet, "bin", |c| c.dotnet_bin());
        } else if is("TestResults") {
            self.local(T::DotNet, "TestResults", |c| {
                c.probe(2, &|file| {
                    has_extension(file, &["trx", "coverage", "coveragexml"])
                        || same_name(file, "coverage.cobertura.xml")
                })
                .ok_or("no generated test report")
            });
        } else if is(".vs") {
            self.local(T::DotNet, ".vs", |_| Ok("Visual Studio state".into()));
        } else if is("target") {
            self.local(T::Rust, "target", |c| c.cargo_target());
            self.local(T::Maven, "target", |_| maven_target(listing));
        } else if is("node_modules") {
            self.local(T::JavaScript, "node_modules", |_| Ok("installed packages".into()));
        } else if is(".turbo") {
            self.local(T::JavaScript, ".turbo", |c| c.turbo());
        } else if is(".svelte-kit") {
            self.local(T::JavaScript, ".svelte-kit", |_| {
                let layout = ["generated", "output", "types", "ambient.d.ts", "non-ambient.d.ts"];
                at_least(listing, 2, &layout).ok_or("no SvelteKit output layout")
            });
        } else if is(".next") {
            self.local(T::NextJs, ".next", |_| {
                let layout = ["cache", "server", "static", "trace", "types", "dev"];
                any_of(listing, &["BUILD_ID", "build-manifest.json"])
                    .or_else(|| at_least(listing, 2, &layout))
                    .ok_or("no Next.js output markers")
            });
        } else if is(".nuxt") {
            self.local(T::Nuxt, ".nuxt", |_| {
                any_of(listing, &["nuxt.d.ts", "nuxt.json", "nitro.json"])
                    .or_else(|| at_least(listing, 2, &["App.js", "client.js", "router.js"]))
                    .or_else(|| at_least(listing, 2, &["dist", "dev", "types", "tsconfig.json"]))
                    .ok_or("no Nuxt output markers")
            });
        } else if is(".output") {
            self.local(T::Nuxt, ".output", |_| {
                any_of(listing, &["nitro.json"])
                    .or_else(|| at_least(listing, 2, &["server", "public"]))
                    .ok_or("no Nitro output layout")
            });
        } else if is(".gradle") {
            self.local(T::Gradle, ".gradle", |_| {
                // The Gradle user home has the same name but holds settings and distributions.
                match any_of(listing, &["gradle.properties", "wrapper", "init.d"]) {
                    Some(_) => Err("looks like a Gradle user home"),
                    None => Ok("Gradle project cache".into()),
                }
            });
        } else if is("build") {
            self.local(T::Gradle, "build", |_| gradle_build(listing));
            self.local(T::Dart, "build", |c| c.dart_build());
            self.local(T::Gleam, "build", |c| c.gleam_build());
        } else if is("__pycache__") {
            self.beneath(T::Python, "__pycache__", |_| Ok("Python bytecode cache".into()));
        } else if let Some(venv) = [".venv", "venv"].into_iter().find(|venv| is(venv)) {
            self.beneath(T::Python, venv, |_| {
                any_of(listing, &["pyvenv.cfg"]).ok_or("no pyvenv.cfg")
            });
        } else if let Some(cache) =
            [".pytest_cache", ".ruff_cache", ".mypy_cache"].into_iter().find(|cache| is(cache))
        {
            self.beneath(T::Python, cache, |_| Ok("Python tool cache".into()));
        } else if is(".dart_tool") {
            self.local(T::Dart, ".dart_tool", |_| Ok("Dart tool state".into()));
        } else if is("_build") {
            self.local(T::Elixir, "_build", |c| {
                c.child_with(|child| child.has_dir("lib"))
                    .map(|environment| format!("{environment}/lib"))
                    .ok_or("no Mix environment layout")
            });
        } else if is("deps") {
            self.local(T::Elixir, "deps", |c| c.mix_deps());
        } else if is(".stack-work") {
            self.local(T::Haskell, ".stack-work", |_| {
                any_of(listing, &["dist", "install", "stack.sqlite3"])
                    .ok_or("no Stack output layout")
            });
        } else if is("dist-newstyle") {
            self.local(T::Haskell, "dist-newstyle", |_| {
                at_least(listing, 2, &["build", "cache", "packagedb", "tmp"])
                    .ok_or("no Cabal output layout")
            });
        } else if let Some(cache) = [".zig-cache", "zig-cache"].into_iter().find(|dir| is(dir)) {
            self.local(T::Zig, cache, |_| {
                at_least(listing, 2, &["b", "h", "o", "z", "tmp"]).ok_or("no Zig cache layout")
            });
        } else if is("zig-out") {
            self.local(T::Zig, "zig-out", |_| {
                let layout = ["bin", "lib", "include"].into_iter().find(|dir| listing.has_dir(dir));
                layout.map(str::to_owned).ok_or("no Zig install layout")
            });
        } else if is("downloads") {
            self.sdk(VCPKG_ROOT, "downloads", |_| {
                any_of(listing, &["tools", "temp"])
                    .or_else(|| listing.files().find(|file| is_archive(file)).map(str::to_owned))
                    .ok_or("no downloaded archives or tools")
            });
            self.sdk(EMSDK_MANIFEST, "downloads", |_| {
                let archive = listing.files().find(|file| is_archive(file));
                archive.map(str::to_owned).ok_or("no downloaded archives")
            });
        } else if is("buildtrees") {
            self.sdk(VCPKG_ROOT, "buildtrees", |c| {
                c.probe(1, &|file| has_extension(file, &["log"])).ok_or("no vcpkg build logs")
            });
        } else if is("packages") {
            self.sdk(VCPKG_ROOT, "packages", |c| {
                c.child_with(|package| package.has_file("BUILD_INFO"))
                    .map(|package| format!("{package}/BUILD_INFO"))
                    .ok_or("no staged vcpkg packages")
            });
        } else if is("vcpkg_installed") {
            self.vcpkg_installed();
        }
        if listing.has_file(EMSDK_VERSION) {
            self.emsdk_component();
        }
        self.cmake(name);
    }

    /// Applies a rule whose artifact must sit directly in the project root.
    fn local(
        &mut self,
        technology: Technology,
        artifact: &str,
        evidence: impl FnOnce(&Self) -> Evidence,
    ) {
        let owner = self.parent.project.as_ref().filter(|p| p.has(technology)).cloned();
        self.apply(owner, technology, artifact, evidence);
    }

    /// Applies a rule whose artifact may be anywhere below the nearest matching project.
    fn beneath(
        &mut self,
        technology: Technology,
        artifact: &str,
        evidence: impl FnOnce(&Self) -> Evidence,
    ) {
        let owner = self.parent.projects().find(|p| p.has(technology)).cloned();
        self.apply(owner, technology, artifact, evidence);
    }

    /// Applies a rule for a directory that an SDK or package manager manages directly in its own
    /// root, which is recognized by `marker`.
    fn sdk(&mut self, marker: &str, artifact: &str, evidence: impl FnOnce(&Self) -> Evidence) {
        let owner = self.parent.project.as_ref().filter(|p| has_marker(p, marker)).cloned();
        self.apply(owner, Technology::Cpp, artifact, evidence);
    }

    /// Packages that vcpkg installs from a project's manifest. Packages installed in classic mode
    /// are not recorded anywhere else, so the vcpkg root's own `installed` is never a candidate.
    fn vcpkg_installed(&mut self) {
        let parent = self.parent;
        let owner = parent.project.as_ref().filter(|p| p.has(Technology::Cpp));
        let owner = owner.filter(|_| parent.listing.has_file("vcpkg.json")).cloned();
        self.apply(owner, Technology::Cpp, "vcpkg_installed", |c| {
            let status = Listing::read(&c.path.join("vcpkg"), false)
                .is_ok_and(|vcpkg| c.listing.has_dir("vcpkg") && vcpkg.has_file("status"));
            if status {
                Ok("adjacent vcpkg.json, vcpkg/status".into())
            } else {
                Err("no vcpkg/status")
            }
        });
    }

    /// A component that emsdk installed, in its root or one level below (`node/<version>`).
    /// Everything else in an emsdk checkout, including user files, has no version file.
    fn emsdk_component(&mut self) {
        let frames = std::iter::successors(Some(self.parent), |frame| frame.parent).take(2);
        let nearest = frames.filter_map(|frame| frame.project.as_ref()).next();
        let owner = nearest.filter(|p| has_marker(p, EMSDK_MANIFEST)).cloned();
        self.apply(owner, Technology::Cpp, "emsdk-component", |_| {
            Ok(format!("{EMSDK_VERSION} written by emsdk install"))
        });
    }

    fn apply(
        &mut self,
        owner: Option<Arc<Project>>,
        technology: Technology,
        artifact: &str,
        evidence: impl FnOnce(&Self) -> Evidence,
    ) {
        let Some(owner) = owner else { return };
        match evidence(self) {
            Ok(found) => {
                let mut reasons = owner.markers_for(technology);
                reasons.push(format!("{artifact}: {found}"));
                self.result.matches.push(RuleMatch {
                    technology,
                    owner,
                    artifact: artifact.to_owned(),
                    reasons,
                    custom: false,
                });
            }
            Err(missing) => self
                .result
                .near_misses
                .push(format!("possible {} {artifact}: {missing}", technology.label())),
        }
    }

    fn cmake(&mut self, name: &str) {
        let is_build_root = is_cmake_build_root(self.listing);
        let is_cmake = |project: &&Arc<Project>| is_cmake_project(project);
        let Some(owner) = self.parent.projects().find(is_cmake).cloned() else { return };
        let preset = owner.preset_dirs.iter().find(|(dir, _)| dir == self.path).map(|(_, p)| p);

        if is_build_root {
            let mut found = "CMakeCache.txt, CMakeFiles".to_owned();
            if let Some(preset) = preset {
                found.push_str(&format!(" (preset '{preset}')"));
            }
            self.apply(Some(owner), Technology::Cpp, "cmake-build", |_| Ok(found));
        } else if same_name(name, "CMakeFiles") {
            let siblings = self.parent.listing;
            self.apply(Some(owner), Technology::Cpp, "CMakeFiles", |_| {
                any_of(siblings, &["CMakeCache.txt", "cmake_install.cmake"])
                    .map(|marker| format!("adjacent {marker}"))
                    .ok_or("no adjacent CMake build markers")
            });
        } else if preset.is_some() || name.starts_with("cmake-build-") {
            self.apply(Some(owner), Technology::Cpp, "cmake-build", |_| {
                Err("no CMakeCache.txt with generated CMakeFiles")
            });
        }
    }

    fn dotnet_obj(&self) -> Evidence {
        const SUFFIXES: &[&str] = &[
            ".nuget.g.props",
            ".nuget.g.targets",
            ".nuget.dgspec.json",
            ".filelistabsolute.txt",
            ".corecompileinputs.cache",
            ".assemblyreference.cache",
            ".assemblyinfoinputs.cache",
        ];
        self.require_dotnet_project_file()?;
        self.probe(3, &|file| {
            let file = file.to_ascii_lowercase();
            matches!(file.as_str(), "project.assets.json" | "project.nuget.cache")
                || SUFFIXES.iter().any(|suffix| file.ends_with(suffix))
                || file.starts_with("designtimeresolveassemblyreferences")
        })
        .ok_or("no generated MSBuild or NuGet files")
    }

    fn dotnet_bin(&self) -> Evidence {
        const SOURCES: &[&str] =
            &["cs", "fs", "vb", "csproj", "fsproj", "vbproj", "sln", "slnx", "sh", "ps1"];
        self.require_dotnet_project_file()?;
        if self.listing.files().any(|file| has_extension(file, SOURCES)) {
            return Err("contains source or script files");
        }
        if let Some(found) = configuration_output(self.path, self.listing, true) {
            return Ok(found);
        }
        // Other layouts (custom configurations, old web projects) must contain files named after
        // the project, so checked-in third-party assemblies are never mistaken for output.
        let stems: Vec<_> = self.parent.listing.files().filter_map(dotnet_project_stem).collect();
        let is_output = |file: &str| {
            let file = file.to_ascii_lowercase();
            stems.iter().any(|stem| {
                file.strip_prefix(stem.as_str())
                    .is_some_and(|rest| matches!(rest, ".deps.json" | ".runtimeconfig.json"))
            })
        };
        if let Some(found) = self.probe(4, &is_output) {
            return Ok(found);
        }
        let has_assembly_and_symbols = |stem: &&String| {
            let has = |extension: &str| {
                let expected = format!("{stem}.{extension}");
                self.listing.files().any(|file| file.eq_ignore_ascii_case(&expected))
            };
            has("pdb") && (has("dll") || has("exe"))
        };
        stems
            .iter()
            .find(has_assembly_and_symbols)
            .map(|stem| format!("{stem} assembly and symbols"))
            .ok_or("no recognized .NET configuration output")
    }

    /// Solution-only directories do not own `bin` or `obj`.
    fn require_dotnet_project_file(&self) -> Result<(), &'static str> {
        if self.parent.listing.files().any(|file| dotnet_project_stem(file).is_some()) {
            Ok(())
        } else {
            Err("no .NET project file beside it")
        }
    }

    fn cargo_target(&self) -> Evidence {
        let is_profile = |dir: &Listing| {
            dir.has_dir(".fingerprint") || (dir.has_dir("deps") && dir.has_dir("incremental"))
        };
        any_of(self.listing, &[".rustc_info.json", "CACHEDIR.TAG"])
            .or_else(|| self.child_with(is_profile))
            .or_else(|| {
                // Cross-compiled output: target/<triple>/<profile>.
                self.listing.dirs().take(PROBE_BUDGET).find_map(|triple| {
                    let path = self.path.join(triple);
                    let listing = Listing::read(&path, false).ok()?;
                    let profile = child_with(&path, &listing, is_profile)?;
                    Some(format!("{triple}/{profile}"))
                })
            })
            .ok_or("no Cargo output markers")
    }

    fn turbo(&self) -> Evidence {
        let siblings = self.parent.listing;
        if siblings.has_file("turbo.json") || siblings.has_file("turbo.jsonc") {
            return Ok("adjacent Turbo configuration".into());
        }
        self.listing
            .files()
            .find(|file| file.starts_with("turbo-") && has_extension(file, &["log"]))
            .map(str::to_owned)
            .or_else(|| any_of(self.listing, &["cache", "daemon", "cookies"]))
            .ok_or("no Turbo configuration or cache layout")
    }

    fn dart_build(&self) -> Evidence {
        const MARKERS: &[&str] =
            &[".last_build_id", "flutter_assets", "unit_test_assets", "native_assets"];
        any_of(self.listing, MARKERS)
            .or_else(|| {
                self.probe(2, &|file| {
                    has_extension(file, &["dill"])
                        || matches!(file, "flutter_bootstrap.js" | "flutter_service_worker.js")
                })
            })
            .ok_or("no generated Dart or Flutter output")
    }

    fn gleam_build(&self) -> Evidence {
        let packages = Listing::read(&self.path.join("packages"), false).ok();
        if self.listing.has_dir("packages")
            && packages.is_some_and(|packages| packages.has_file("packages.toml"))
        {
            return Ok("packages/packages.toml".into());
        }
        let outputs = any_of(self.listing, &["dev", "prod", "lsp"]);
        match (self.listing.has_dir("packages"), outputs) {
            (true, Some(outputs)) => Ok(format!("packages, {outputs}")),
            _ => Err("no Gleam package and output layout"),
        }
    }

    fn mix_deps(&self) -> Evidence {
        if !self.parent.listing.has_file("mix.lock") {
            return Err("no adjacent mix.lock");
        }
        self.child_with(|dependency| dependency.has_file(".hex") || dependency.has_file(".fetch"))
            .map(|dependency| format!("mix.lock, checkout of {dependency}"))
            .ok_or("no Mix dependency checkouts")
    }

    fn probe(&self, depth: usize, wanted: &dyn Fn(&str) -> bool) -> Option<String> {
        find_file(self.path, self.listing, depth, &Cell::new(PROBE_BUDGET), wanted)
    }

    fn child_with(&self, wanted: impl Fn(&Listing) -> bool) -> Option<String> {
        child_with(self.path, self.listing, wanted)
    }
}

fn match_custom(
    path: &Path,
    project: &Arc<Project>,
    rule: &CustomRule,
    result: &mut Classification,
) {
    let is_here = |directory: &&String| is_path_at(path, project, directory);
    let Some(directory) = rule.directories.iter().find(is_here) else { return };
    let is_missing = |entry: &&String| {
        // Collecting components yields native separators, which verbatim Windows paths require.
        let entry: std::path::PathBuf = Path::new(entry.as_str()).components().collect();
        path.join(entry).symlink_metadata().is_err()
    };
    if let Some(missing) = rule.required_entries.iter().find(is_missing) {
        let message = format!("custom rule '{}': required entry '{missing}' is missing", rule.id);
        result.near_misses.push(message);
        return;
    }
    let mut reasons = project.markers_for(rule.language);
    reasons.extend(rule.required_entries.iter().map(|entry| format!("{directory}/{entry}")));
    reasons.push(format!("custom rule '{}'", rule.id));
    result.matches.push(RuleMatch {
        technology: rule.language,
        owner: Arc::clone(project),
        artifact: directory.clone(),
        reasons,
        custom: true,
    });
}

/// Component-wise comparison of `path` with `project/directory`.
fn is_path_at(path: &Path, project: &Project, directory: &str) -> bool {
    let Ok(relative) = path.strip_prefix(&project.path) else { return false };
    let actual: Vec<_> = relative.components().collect();
    let expected: Vec<_> = Path::new(directory).components().collect();
    actual.len() == expected.len()
        && actual.iter().zip(&expected).all(|(a, b)| {
            match (a.as_os_str().to_str(), b.as_os_str().to_str()) {
                (Some(a), Some(b)) => same_name(a, b),
                _ => false,
            }
        })
}

/// Finds assemblies below a recognized configuration or target framework directory.
fn configuration_output(path: &Path, listing: &Listing, platforms: bool) -> Option<String> {
    const PLATFORMS: &[&str] = &["x64", "x86", "arm", "arm64", "Any CPU", "AnyCPU"];
    let is_assembly = |file: &str| has_extension(file, &["dll", "exe", "pdb"]);
    let is_one_of = |dir: &str, names: &[&str]| names.iter().any(|n| dir.eq_ignore_ascii_case(n));
    listing.dirs().find_map(|dir| {
        let child = path.join(dir);
        let found = if is_one_of(dir, &["Debug", "Release"]) || is_target_framework(dir) {
            let listing = Listing::read(&child, false).ok()?;
            find_file(&child, &listing, 3, &Cell::new(PROBE_BUDGET), &is_assembly)
        } else if platforms && is_one_of(dir, PLATFORMS) {
            configuration_output(&child, &Listing::read(&child, false).ok()?, false)
        } else {
            None
        };
        found.map(|file| format!("{dir}/{file}"))
    })
}

fn is_target_framework(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let Some(rest) = name.strip_prefix("net") else { return false };
    let version =
        rest.strip_prefix("standard").or_else(|| rest.strip_prefix("coreapp")).unwrap_or(rest);
    version.starts_with(|c: char| c.is_ascii_digit())
}

/// Lower-cased assembly name implied by a .NET project file name.
fn dotnet_project_stem(file: &str) -> Option<String> {
    let (stem, _) = file.rsplit_once('.')?;
    has_extension(file, &["csproj", "fsproj", "vbproj"]).then(|| stem.to_ascii_lowercase())
}

fn maven_target(listing: &Listing) -> Evidence {
    const MARKERS: &[&str] = &[
        "maven-status",
        "maven-archiver",
        "surefire-reports",
        "failsafe-reports",
        "generated-sources",
        "generated-test-sources",
    ];
    any_of(listing, MARKERS)
        .or_else(|| at_least(listing, 2, &["classes", "test-classes"]))
        .ok_or("no Maven output layout")
}

fn gradle_build(listing: &Listing) -> Evidence {
    const MARKERS: &[&str] = &[
        "classes",
        "tmp",
        "generated",
        "reports",
        "libs",
        "test-results",
        "intermediates",
        "outputs",
        "kotlin",
    ];
    at_least(listing, 2, MARKERS).ok_or("fewer than two Gradle output markers")
}

/// Checks a file extension, ignoring ASCII case.
pub fn has_extension(file: &str, extensions: &[&str]) -> bool {
    file.rsplit_once('.')
        .is_some_and(|(_, actual)| extensions.iter().any(|e| actual.eq_ignore_ascii_case(e)))
}

fn any_of(listing: &Listing, names: &[&str]) -> Option<String> {
    at_least(listing, 1, names)
}

/// Returns the present names if at least `count` of them exist as files or directories.
fn at_least(listing: &Listing, count: usize, names: &[&str]) -> Option<String> {
    let exists = |name: &&str| listing.has_file(name) || listing.has_dir(name);
    let found: Vec<&str> = names.iter().copied().filter(exists).collect();
    (found.len() >= count).then(|| found.join(", "))
}

fn child_with(path: &Path, listing: &Listing, wanted: impl Fn(&Listing) -> bool) -> Option<String> {
    listing
        .dirs()
        .take(PROBE_BUDGET)
        .find(|dir| Listing::read(&path.join(dir), false).is_ok_and(|child| wanted(&child)))
        .map(str::to_owned)
}

/// Depth-first search for a file, limited by depth and by a shared directory budget.
fn find_file(
    path: &Path,
    listing: &Listing,
    depth: usize,
    budget: &Cell<usize>,
    wanted: &dyn Fn(&str) -> bool,
) -> Option<String> {
    if let Some(file) = listing.files().find(|file| wanted(file)) {
        return Some(file.to_owned());
    }
    if depth == 0 {
        return None;
    }
    listing.dirs().find_map(|dir| {
        budget.set(budget.get().checked_sub(1)?);
        let child = path.join(dir);
        let listing = Listing::read(&child, false).ok()?;
        find_file(&child, &listing, depth - 1, budget, wanted).map(|file| format!("{dir}/{file}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_frameworks_are_recognized() {
        for name in ["net8.0", "net48", "netstandard2.0", "netcoreapp3.1", "net9.0-windows"] {
            assert!(is_target_framework(name), "{name}");
        }
        for name in ["net", "network", "netstandard", "tools"] {
            assert!(!is_target_framework(name), "{name}");
        }
    }
}
