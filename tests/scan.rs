//! End-to-end tests of the read-only commands against temporary project trees.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

/// A scan root plus an isolated user configuration directory.
struct Fixture {
    temp: TempDir,
}

impl Fixture {
    /// Creates the listed files. A trailing `/` creates an empty directory instead.
    fn new(paths: &[&str]) -> Self {
        let temp = tempfile::tempdir().expect("temporary directory");
        let fixture = Self { temp };
        fs::create_dir(fixture.root()).expect("root");
        for path in paths {
            fixture.write(path, "x");
        }
        fixture
    }

    fn root(&self) -> PathBuf {
        self.temp.path().join("my projects ñ")
    }

    fn write(&self, path: &str, content: &str) {
        let target = self.root().join(path);
        if path.ends_with('/') {
            fs::create_dir_all(target).expect("directory");
            return;
        }
        fs::create_dir_all(target.parent().expect("parent")).expect("directory");
        let content = match (content, path.rsplit('/').next()) {
            ("x", Some("package.json" | "CMakePresets.json")) => "{}",
            _ => content,
        };
        fs::write(target, content).expect("file");
    }

    fn user_config(&self, content: &str) {
        let directory = self.temp.path().join("config").join("clearcode");
        fs::create_dir_all(&directory).expect("directory");
        fs::write(directory.join("config.toml"), content).expect("configuration");
    }

    fn run(&self, args: &[&str]) -> Output {
        let config = self.temp.path().join("config");
        Command::new(env!("CARGO_BIN_EXE_clearcode"))
            .args(args)
            .current_dir(self.root())
            .env("APPDATA", &config)
            .env("XDG_CONFIG_HOME", &config)
            .output()
            .expect("clearcode runs")
    }

    fn json(&self, args: &[&str], code: i32) -> Value {
        let output = self.run(&[args, &["--format", "json"]].concat());
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{errors}");
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    fn scan(&self, args: &[&str]) -> Value {
        self.json(&[&["scan"], args].concat(), 0)
    }

    /// Converts reported absolute paths to root-relative ones with forward slashes.
    fn relative(&self, report: &Value, list: &str) -> Vec<String> {
        let root = report["root"].as_str().expect("root");
        let items = report[list].as_array().expect("array").iter();
        items
            .map(|item| {
                let path = Path::new(item["path"].as_str().expect("path"));
                let relative = path.strip_prefix(root).expect("beneath root");
                relative.to_str().expect("UTF-8").replace('\\', "/")
            })
            .collect()
    }

    fn candidates(&self, args: &[&str]) -> Vec<String> {
        self.relative(&self.scan(args), "candidates")
    }

    fn snapshot(&self) -> Vec<(PathBuf, u64)> {
        fn visit(path: &Path, found: &mut Vec<(PathBuf, u64)>) {
            for entry in fs::read_dir(path).expect("directory") {
                let entry = entry.expect("entry");
                let metadata = entry.metadata().expect("metadata");
                found.push((entry.path(), metadata.len()));
                if metadata.is_dir() {
                    visit(&entry.path(), found);
                }
            }
        }
        let mut found = Vec::new();
        visit(self.temp.path(), &mut found);
        found.sort();
        found
    }
}

fn skip_messages(report: &Value, category: &str) -> Vec<String> {
    let notes = report["skipped"].as_array().expect("array").iter();
    notes
        .filter(|note| note["category"] == category)
        .map(|note| note["message"].as_str().expect("message").to_owned())
        .collect()
}

#[test]
fn every_technology_has_positive_candidates() {
    // Technology, files to create, expected candidates.
    let cases: &[(&str, &[&str], &[&str])] = &[
        (
            "dotnet",
            &[
                "a.csproj",
                "obj/project.assets.json",
                "bin/Debug/net8.0/a.dll",
                "TestResults/run/r.trx",
                ".vs/x",
            ],
            &[".vs", "TestResults", "bin", "obj"],
        ),
        ("dotnet", &["a.fsproj", "bin/x64/Release/a.exe"], &["bin"]),
        ("dotnet", &["a.vbproj", "bin/a.dll", "bin/a.pdb"], &["bin"]),
        ("dotnet", &["a.csproj", "bin/Staging/net8.0/A.deps.json"], &["bin"]),
        ("dotnet", &["all.slnx", ".vs/x"], &[".vs"]),
        ("rust", &["Cargo.toml", "target/.rustc_info.json"], &["target"]),
        ("rust", &["Cargo.toml", "target/CACHEDIR.TAG"], &["target"]),
        ("rust", &["Cargo.toml", "target/debug/.fingerprint/x"], &["target"]),
        ("rust", &["Cargo.toml", "target/wasm32/release/.fingerprint/x"], &["target"]),
        (
            "javascript",
            &["package.json", "node_modules/a/package.json", ".turbo/turbo-build.log"],
            &[".turbo", "node_modules"],
        ),
        ("nextjs", &["package.json", "next.config.mjs", ".next/BUILD_ID"], &[".next"]),
        (
            "nextjs",
            &["package.json", "next.config.js", ".next/package.json", ".next/BUILD_ID"],
            &[".next"],
        ),
        (
            "nuxt",
            &["package.json", "nuxt.config.ts", ".nuxt/nuxt.d.ts", ".output/nitro.json"],
            &[".nuxt", ".output"],
        ),
        (
            "cpp",
            &[
                "CMakeLists.txt",
                "out/x64/CMakeCache.txt",
                "out/x64/CMakeFiles/x",
                "out/x64/Makefile",
                "out/x64/a.sln",
                "cmake-build-debug/CMakeCache.txt",
                "cmake-build-debug/CMakeFiles/x",
            ],
            &["cmake-build-debug", "out/x64"],
        ),
        ("cpp", &["CMakeLists.txt", "CMakeCache.txt", "CMakeFiles/x"], &["CMakeFiles"]),
        ("maven", &["pom.xml", "target/maven-status/x"], &["target"]),
        (
            "gradle",
            &["build.gradle.kts", ".gradle/x", "build/classes/x", "build/tmp/x"],
            &[".gradle", "build"],
        ),
        (
            "python",
            &[
                "pyproject.toml",
                "src/pkg/__pycache__/a.pyc",
                ".venv/pyvenv.cfg",
                ".venv/lib/__pycache__/b.pyc",
                ".pytest_cache/x",
                ".ruff_cache/x",
                ".mypy_cache/x",
            ],
            &[".mypy_cache", ".pytest_cache", ".ruff_cache", ".venv", "src/pkg/__pycache__"],
        ),
        ("go", &["go.mod", "bin/tool", "vendor/x"], &[]),
        (
            "dart",
            &["pubspec.yaml", ".dart_tool/x", "build/flutter_assets/x"],
            &[".dart_tool", "build"],
        ),
        (
            "elixir",
            &["mix.exs", "mix.lock", "_build/dev/lib/x", "deps/a/.hex"],
            &["_build", "deps"],
        ),
        (
            "haskell",
            &["a.cabal", ".stack-work/dist/x", "dist-newstyle/cache/x", "dist-newstyle/build/x"],
            &[".stack-work", "dist-newstyle"],
        ),
        (
            "zig",
            &["build.zig", ".zig-cache/o/x", ".zig-cache/h/x", "zig-out/bin/x"],
            &[".zig-cache", "zig-out"],
        ),
        ("gleam", &["gleam.toml", "build/packages/packages.toml", "build/dev/x"], &["build"]),
    ];
    for (technology, files, expected) in cases {
        let fixture = Fixture::new(files);
        let report = fixture.scan(&["--language", technology]);
        assert_eq!(fixture.relative(&report, "candidates"), *expected, "{technology}: {files:?}");
        assert_eq!(fixture.relative(&report, "projects"), [""], "{technology}: {files:?}");
    }
}

#[test]
fn every_marker_is_detected() {
    for (technology, markers) in [
        ("dotnet", &["a.csproj", "a.fsproj", "a.vbproj", "a.sln", "a.slnx"][..]),
        ("rust", &["Cargo.toml"]),
        ("javascript", &["package.json"]),
        ("cpp", &["CMakeLists.txt", "CMakePresets.json", "a.vcxproj", "Makefile", "makefile"]),
        ("maven", &["pom.xml"]),
        ("gradle", &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]),
        ("python", &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", "Pipfile"]),
        ("go", &["go.mod", "go.work"]),
        ("dart", &["pubspec.yaml"]),
        ("elixir", &["mix.exs"]),
        ("haskell", &["stack.yaml", "cabal.project", "a.cabal"]),
        ("zig", &["build.zig", "build.zig.zon"]),
        ("gleam", &["gleam.toml"]),
    ] {
        for marker in markers {
            let fixture = Fixture::new(&[&format!("p/{marker}")]);
            let report = fixture.json(&["projects"], 0);
            assert_eq!(fixture.relative(&report, "projects"), ["p"], "{marker}");
            assert_eq!(report["projects"][0]["technologies"][0], technology, "{marker}");
            assert_eq!(report["projects"][0]["markers"][0], *marker);
        }
    }
}

#[test]
fn directories_without_evidence_are_preserved() {
    for files in [
        &["a.csproj", "obj/model.obj", "bin/tool.dll", "TestResults/notes.txt"][..],
        &["a.csproj", "bin/Debug/a.dll", "bin/deploy.ps1"],
        &["a.sln", "bin/Debug/a.dll", "obj/project.assets.json"],
        &["Cargo.toml", "target/main.rs"],
        &["pom.xml", "target/notes.txt"],
        &["package.json", "dist/x", "build/x", "out/x", ".turbo/notes", ".next/BUILD_ID"],
        &["package.json", "next.config.js", ".next/notes"],
        &["package.json", "nuxt.config.js", ".nuxt/notes", ".output/notes"],
        &["CMakeLists.txt", "build/CMakeCache.txt", "cmake-build-x/a.c", "CMakeFiles/x"],
        &["Makefile", "build/a.o", "bin/a"],
        &["build.gradle", "build/libs/x"],
        &["build.gradle", ".gradle/wrapper/x"],
        &["setup.py", "venv/a.py", "build/x"],
        &["go.mod", "bin/x", "vendor/x"],
        &["pubspec.yaml", "build/notes"],
        &["mix.exs", "_build/notes", "deps/a/.hex"],
        &["stack.yaml", ".stack-work/notes", "dist-newstyle/notes"],
        &["build.zig", "zig-cache/notes", "zig-out/notes"],
        &["gleam.toml", "build/notes"],
        // Artifact layouts that no project owns.
        &["target/CACHEDIR.TAG", "obj/project.assets.json", "__pycache__/a.pyc"],
    ] {
        let fixture = Fixture::new(files);
        assert_eq!(fixture.candidates(&[]), [""; 0], "{files:?}");
    }
}

#[test]
fn near_misses_are_explained() {
    let fixture = Fixture::new(&["Cargo.toml", "target/main.rs"]);
    let messages = skip_messages(&fixture.scan(&[]), "ambiguous");
    assert_eq!(messages, ["possible Rust target: no Cargo output markers"]);
    let text = fixture.run(&["scan", "--verbose"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("no Cargo output markers"));
}

#[test]
fn an_artifact_name_used_by_a_real_project_is_a_project() {
    let fixture = Fixture::new(&[
        "settings.gradle",
        "build/build.gradle",
        "build/classes/x",
        "build/tmp/x",
        "build/build/classes/x",
        "build/build/tmp/x",
    ]);
    let report = fixture.scan(&[]);
    assert_eq!(fixture.relative(&report, "projects"), ["", "build"]);
    assert_eq!(fixture.relative(&report, "candidates"), ["build/build"]);
}

#[test]
fn nested_projects_are_found_but_dependencies_are_not() {
    let fixture = Fixture::new(&[
        "package.json",
        "node_modules/dep/package.json",
        "node_modules/dep/node_modules/x/package.json",
        "apps/web/package.json",
        "apps/web/node_modules/y/package.json",
        ".hidden/tool/Cargo.toml",
        "orphan/node_modules/z/package.json",
    ]);
    for command in ["scan", "projects"] {
        let report = fixture.json(&[command], 0);
        let projects = fixture.relative(&report, "projects");
        assert_eq!(projects, ["", ".hidden/tool", "apps/web"], "{command}");
    }
    assert_eq!(fixture.candidates(&[]), ["apps/web/node_modules", "node_modules"]);
}

#[test]
fn multiple_technologies_share_a_root_and_a_candidate() {
    let fixture = Fixture::new(&[
        "Cargo.toml",
        "pom.xml",
        "target/.rustc_info.json",
        "target/maven-status/x",
    ]);
    let report = fixture.scan(&[]);
    let candidate = &report["candidates"][0];
    assert_eq!(report["candidates"].as_array().map(Vec::len), Some(1));
    assert_eq!(candidate["technology"], "rust");
    assert_eq!(candidate["technologies"], serde_json::json!(["rust", "maven"]));
    assert_eq!(fixture.scan(&["--language", "maven"])["candidates"][0]["technology"], "maven");
}

#[test]
fn totals_are_additive_and_candidates_are_counted_once() {
    let fixture = Fixture::new(&["Cargo.toml"]);
    fixture.write("src/main.rs", "12345");
    fixture.write("target/CACHEDIR.TAG", "123");
    fixture.write("target/debug/deps/lib", "1234567");
    fixture.write(".git/objects/pack", "not counted");
    let report = fixture.scan(&[]);
    let totals = &report["totals"];
    assert_eq!(totals["bytes"], 1 + 5 + 3 + 7);
    assert_eq!(totals["files"], 4);
    assert_eq!(totals["directories"], 5);
    assert_eq!(totals["candidate_bytes"], 10);
    assert_eq!(totals["candidate_files"], 2);
    assert_eq!(totals["remaining_bytes"], 6);
    assert_eq!(report["breakdown"][0]["artifact"], "target");
    assert_eq!(report["breakdown"][0]["bytes"], 10);
    assert_eq!(report["projects_by_technology"]["rust"], 1);

    // Filters restrict candidates, never the measured totals.
    let filtered = fixture.scan(&["--language", "go"]);
    assert_eq!(filtered["totals"]["bytes"], 16);
    assert_eq!(filtered["totals"]["candidates"], 0);
}

#[test]
fn empty_directory_is_a_successful_scan() {
    let report = Fixture::new(&[]).scan(&[]);
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["complete"], true);
    assert_eq!(report["totals"]["bytes"], 0);
    assert_eq!(report["totals"]["directories"], 1);
}

#[test]
fn git_metadata_protects_a_candidate() {
    for marker in ["node_modules/dep/.git", "node_modules/dep/.git/HEAD"] {
        let fixture = Fixture::new(&["package.json", marker]);
        let report = fixture.scan(&[]);
        assert_eq!(report["totals"]["candidates"], 0, "{marker}");
        let messages = skip_messages(&report, "protected");
        assert!(messages[0].contains("Git metadata"), "{messages:?}");
    }
}

#[test]
fn exclusions_remove_subtrees_and_protect_enclosing_candidates() {
    let fixture = Fixture::new(&[
        "a/Cargo.toml",
        "a/target/CACHEDIR.TAG",
        "b/Cargo.toml",
        "b/target/CACHEDIR.TAG",
        "b/target/keep/x",
    ]);
    let report = fixture.scan(&["--exclude", "a", "--exclude", "b/target/keep"]);
    assert_eq!(fixture.relative(&report, "projects"), ["b"]);
    assert_eq!(report["totals"]["candidates"], 0);
    assert_eq!(report["totals"]["files"], 2);

    let absolute = fixture.root().join("a").join("..").join("a");
    let absolute = absolute.to_str().expect("UTF-8");
    assert_eq!(fixture.candidates(&["--exclude", absolute]), ["b/target"]);
    assert_eq!(fixture.run(&["scan", "--exclude", "."]).status.code(), Some(1));
    let missing = fixture.scan(&["--exclude", "typo"]);
    assert_eq!(missing["issues"][0]["category"], "selection");
}

#[test]
fn project_filter_selects_exact_projects() {
    let fixture = Fixture::new(&[
        "a/Cargo.toml",
        "a/target/CACHEDIR.TAG",
        "b/Cargo.toml",
        "b/target/CACHEDIR.TAG",
        "c/x",
    ]);
    let report = fixture.scan(&["--project", "./a"]);
    assert_eq!(fixture.relative(&report, "candidates"), ["a/target"]);
    assert_eq!(fixture.relative(&report, "projects"), ["a"]);
    for invalid in ["c", "missing", ".."] {
        let output = fixture.run(&["scan", "--project", invalid]);
        assert_eq!(output.status.code(), Some(1), "{invalid}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("project"));
    }
}

#[test]
fn filters_apply_before_overlaps_are_collapsed() {
    let fixture = Fixture::new(&[
        "package.json",
        "pyproject.toml",
        "node_modules/gyp/__pycache__/a.pyc",
        "node_modules/gyp/package.json",
    ]);
    assert_eq!(fixture.candidates(&[]), ["node_modules"]);
    let python = fixture.scan(&["--language", "python"]);
    assert_eq!(fixture.relative(&python, "candidates"), ["node_modules/gyp/__pycache__"]);
    assert_eq!(fixture.relative(&python, "projects"), [""]);
}

#[test]
fn framework_detection_reads_package_json() {
    let fixture = Fixture::new(&["web/.next/BUILD_ID", "bad/.next/BUILD_ID"]);
    fixture.write("web/package.json", "\u{feff}{\"dependencies\": {\"next\": \"15\"}}");
    fixture.write("bad/package.json", "{ not json");
    let report = fixture.scan(&[]);
    assert_eq!(fixture.relative(&report, "candidates"), ["web/.next"]);
    assert_eq!(report["issues"][0]["category"], "manifest");
    // A malformed manifest limits one rule; everything was still measured.
    assert_eq!(report["complete"], true);
}

#[test]
fn custom_rules_and_disabled_rules() {
    let fixture = Fixture::new(&[
        "go.mod",
        "out/cache/x",
        "other/out/cache/x",
        "py/setup.py",
        "py/__pycache__/a.pyc",
    ]);
    let rule = "[rules]\ndisabled = ['python']\n[[custom_rules]]\nid = 'go-cache'\n\
                language = 'go'\nmarkers = ['go.*']\ndirectories = ['out/cache']\n";
    fixture.user_config(rule);
    let report = fixture.scan(&[]);
    assert_eq!(fixture.relative(&report, "candidates"), ["out/cache"]);
    assert_eq!(fixture.relative(&report, "projects"), ["", "py"]);

    fixture.user_config(&format!("{rule}required_entries = ['x', 'missing']\n"));
    assert_eq!(fixture.candidates(&[]), [""; 0]);
}

#[test]
fn explicit_configuration_replaces_user_configuration() {
    let fixture = Fixture::new(&["a/go.mod", "b/go.mod"]);
    fixture.user_config("[scan]\nexclude = ['a', 'not-here']\njobs = 2\n");
    let projects = |args: &[&str]| fixture.relative(&fixture.scan(args), "projects");
    assert_eq!(projects(&[]), ["b"]);
    fs::write(fixture.temp.path().join("other.toml"), "").expect("configuration");
    assert_eq!(projects(&["--config", "../other.toml"]), ["a", "b"]);
    assert_eq!(fixture.run(&["scan", "--config", "missing.toml"]).status.code(), Some(1));
    fixture.user_config("[scan]\nexcludes = []\n");
    let output = fixture.run(&["scan"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("excludes"));
}

#[test]
fn cli_errors_and_help() {
    let fixture = Fixture::new(&["file"]);
    let help = fixture.run(&[]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("scan"));
    assert_eq!(fixture.run(&["scan", "missing"]).status.code(), Some(1));
    assert_eq!(fixture.run(&["scan", "file"]).status.code(), Some(1));
    let language = fixture.run(&["scan", "--language", "cobol"]);
    assert_eq!(language.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&language.stderr).contains("javascript"));
    assert_eq!(fixture.run(&["scan", "--jobs", "0"]).status.code(), Some(2));
}

#[test]
fn scanning_changes_nothing_and_is_deterministic() {
    let fixture = Fixture::new(&[
        "Cargo.toml",
        "target/CACHEDIR.TAG",
        "web/package.json",
        "web/node_modules/a/x",
    ]);
    let before = fixture.snapshot();
    let normalized = |args: &[&str]| {
        let mut report = fixture.scan(args);
        report["duration_ms"] = Value::Null;
        report
    };
    assert_eq!(normalized(&["--jobs", "1"]), normalized(&["--jobs", "8"]));
    let text = fixture.run(&["scan", "--verbose", "--top", "1"]);
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.contains("No files removed."), "{text}");
    assert_eq!(fixture.snapshot(), before);
}

/// Creates a directory link: a junction on Windows, which needs no privileges.
fn link_directory(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("symlink");
    #[cfg(windows)]
    {
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, target])
            .output()
            .expect("mklink runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
}

#[test]
fn links_are_not_followed() {
    let fixture = Fixture::new(&["web/package.json", "web/node_modules/a/x", "real/"]);
    let outside = fixture.temp.path().join("outside");
    fs::create_dir(&outside).expect("directory");
    fs::write(outside.join("Cargo.toml"), "not measured").expect("file");
    link_directory(&outside, &fixture.root().join("real").join("link"));
    link_directory(&outside, &fixture.root().join("web").join("node_modules").join("link"));
    // A link named like an artifact is never a candidate.
    fixture.write("app/package.json", "{}");
    link_directory(&outside, &fixture.root().join("app").join("node_modules"));

    let report = fixture.scan(&[]);
    assert_eq!(fixture.relative(&report, "projects"), ["app", "web"]);
    assert_eq!(fixture.relative(&report, "candidates"), ["web/node_modules"]);
    assert_eq!(report["totals"]["files"], 3);
    assert_eq!(skip_messages(&report, "link").len(), 3);
    // An excluded link is matched by its own path, not by its target.
    let excluded = fixture.scan(&["--exclude", "web/node_modules/link"]);
    assert_eq!(excluded["totals"]["candidates"], 0);
}

/// Denies listing a directory. Returns false if this user bypasses permissions, such as root.
fn deny_listing(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("permissions");
    }
    #[cfg(windows)]
    {
        // *S-1-1-0 is the language-independent identifier of "Everyone".
        let status = Command::new("icacls")
            .arg(path)
            .args(["/deny", "*S-1-1-0:(RD)"])
            .output()
            .expect("icacls");
        assert!(status.status.success());
    }
    fs::read_dir(path).is_err()
}

fn allow_listing(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("permissions");
    }
    #[cfg(windows)]
    Command::new("icacls").arg(path).args(["/remove:d", "*S-1-1-0"]).output().expect("icacls");
}

#[test]
fn unreadable_paths_make_the_scan_partial() {
    let fixture =
        Fixture::new(&["Cargo.toml", "target/CACHEDIR.TAG", "target/locked/x", "b/go.mod"]);
    let locked = fixture.root().join("target").join("locked");
    if !deny_listing(&locked) {
        allow_listing(&locked);
        eprintln!("skipped: this user bypasses directory permissions");
        return;
    }
    let output = fixture.run(&["scan", "--format", "json"]);
    let text = fixture.run(&["scan"]);
    allow_listing(&locked);

    assert_eq!(output.status.code(), Some(2));
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(report["complete"], false);
    assert_eq!(report["issues"][0]["category"], "access");
    assert_eq!(report["totals"]["candidates"], 0);
    assert_eq!(fixture.relative(&report, "projects"), ["", "b"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("INCOMPLETE"));
}

#[test]
fn long_paths_are_measured() {
    let segment = "d".repeat(60);
    let deep = format!("node_modules/{}", [segment.as_str(); 8].join("/"));
    let fixture = Fixture::new(&["package.json"]);
    // The verbatim form is required to create such paths on Windows.
    let root = fs::canonicalize(fixture.root()).expect("root");
    let directory = deep.split('/').fold(root, |path, part| path.join(part));
    fs::create_dir_all(&directory).expect("deep directory");
    fs::write(directory.join("file"), "12345").expect("deep file");
    assert_eq!(fixture.scan(&[])["totals"]["candidate_bytes"], 5);
}

#[cfg(unix)]
#[test]
fn non_utf8_project_paths_fail_instead_of_being_altered() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let fixture = Fixture::new(&[]);
    let project = fixture.root().join(OsStr::from_bytes(b"bad\xff"));
    fs::create_dir(&project).expect("directory");
    fs::write(project.join("go.mod"), "").expect("file");
    let output = fixture.run(&["scan", "--format", "json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("UTF-8"));
}
