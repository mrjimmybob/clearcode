//! Tests that remove files with the production executable.
//!
//! NEVER RUN THESE ON A REAL MACHINE. Use `scripts/test-linux-isolated.sh` or
//! `scripts/test-windows-sandbox.ps1`. They are ignored by default, and even when requested they
//! panic before creating anything unless a container, Windows Sandbox or disposable VM is detected.
//!
//! The executable has no test mode. Every test authorizes its own temporary directory through a
//! generated configuration file, exactly as a user would.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Fixture, MIXED, allow_listing, deny_listing, link_directory, stderr, stdout};
use serde_json::{Value, json};

/// Applies a plan with an explicit configuration that allows only the given roots.
fn apply_with(fixture: &Fixture, plan: &Path, roots: &[&Path]) -> Output {
    let config = fixture.safety_config(roots);
    fixture.run(&[
        "apply",
        plan.to_str().expect("UTF-8"),
        "--config",
        config.to_str().expect("UTF-8"),
    ])
}

/// Applies a plan that may clean the fixture, checks the exit code and returns the output.
fn apply(fixture: &Fixture, plan: &Path, code: i32) -> String {
    let output = apply_with(fixture, plan, &[&fixture.root()]);
    let text = stdout(&output) + &stderr(&output);
    assert_eq!(output.status.code(), Some(code), "{text}");
    text
}

/// Asserts that applying the plan fails as a whole and changes nothing.
fn assert_refused(fixture: &Fixture, plan: &Path, roots: &[&Path], reason: &str) {
    let before = fixture.files();
    let output = apply_with(fixture, plan, roots);
    let errors = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{errors}");
    assert!(errors.contains(reason), "expected '{reason}': {errors}");
    assert_eq!(fixture.files(), before);
}

/// Edits a saved plan.
fn alter(plan: &Path, change: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_slice(&fs::read(plan).expect("plan")).expect("JSON");
    change(&mut value);
    fs::write(plan, value.to_string()).expect("plan");
}

const RUST: &[&str] = &["p/Cargo.toml", "p/target/CACHEDIR.TAG", "p/target/debug/x"];

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn applying_removes_exactly_the_planned_directories() {
    let fixture = Fixture::isolated(MIXED);
    let plan = fixture.save_plan(&[]);
    // An artifact that appears after planning is never picked up.
    fixture.write("late/Cargo.toml", "x");
    fixture.write("late/target/CACHEDIR.TAG", "x");
    let text = apply(&fixture, &plan, 0);
    assert_eq!(
        fixture.files(),
        [
            "app/Cargo.toml",
            "app/src/main.rs",
            "late/Cargo.toml",
            "late/target/CACHEDIR.TAG",
            "tools/bin/run",
            "web/dist/index.html",
            "web/package.json"
        ]
    );
    assert!(!fixture.root().join("app/target").exists());
    assert!(!fixture.root().join("web/node_modules").exists());
    assert!(fixture.root().join("tools/empty/bin").is_dir());
    assert!(text.contains("Removed: 2 | Failed: 0 | Skipped: 0"), "{text}");
    assert!(text.contains("Reclaimed: 5 B"), "{text}");
    assert!(apply(&fixture, &plan, 0).contains("Already gone: 2"));
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn the_old_apply_flag_is_gone() {
    let fixture = Fixture::isolated(MIXED);
    let before = fixture.files();
    let config = fixture.safety_config(&[&fixture.root()]);
    let config = config.to_str().expect("UTF-8");
    for method in ["direct", "native"] {
        let output = fixture.run(&["clean", "--apply", "--method", method, "--config", config]);
        assert_eq!(output.status.code(), Some(2));
    }
    assert_eq!(fixture.files(), before);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn missing_authorization_disables_cleanup() {
    let fixture = Fixture::isolated(MIXED);
    let plan = fixture.save_plan(&[]);
    assert_refused(&fixture, &plan, &[], "destructive operations are disabled");
    let before = fixture.files();
    let plan = plan.to_str().expect("UTF-8");
    // No configuration at all, and one without a safety section.
    let output = fixture.run(&["apply", plan]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("disabled"));
    fixture.user_config("[scan]\njobs = 1\n");
    assert_eq!(fixture.run(&["apply", plan]).status.code(), Some(1));
    assert_eq!(fixture.run(&["apply", plan, "--config", "missing"]).status.code(), Some(1));
    assert_eq!(fixture.files(), before);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn candidates_must_be_strictly_inside_an_allowed_root() {
    let fixture = Fixture::isolated(MIXED);
    let plan = fixture.save_plan(&[]);
    let root = fixture.root();
    let strictly = "not strictly inside an allowed root";
    // One unauthorized candidate refuses the whole plan.
    assert_refused(&fixture, &plan, &[&root.join("app")], strictly);
    assert_refused(&fixture, &plan, &[&fixture.outside()], strictly);
    // The allowed root itself is never removed.
    assert_refused(&fixture, &plan, &[&root.join("app/target"), &root.join("web")], strictly);
    // One invalid root disables everything, even if another would do.
    assert_refused(&fixture, &plan, &[&root, &root.join("missing")], "missing");
    assert_refused(&fixture, &plan, &[&root, &root.join("app/Cargo.toml")], "not a directory");

    let output = apply_with(&fixture, &plan, &[&root.join("app"), &root.join("web")]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
}

/// The accident that led to saved plans and allowed roots: a script lost its temporary directory
/// and cleaned the home directory it happened to be in.
#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn running_in_a_home_directory_by_mistake_is_harmless() {
    let fixture = Fixture::isolated(&[
        "home/.bun/install/global/package.json",
        "home/.bun/install/global/node_modules/x",
        "home/.vscode/extensions/y/package.json",
        "home/.vscode/extensions/y/node_modules/x",
        "home/AppData/Local/Programs/app/package.json",
        "home/AppData/Local/Programs/app/node_modules/x",
        "home/dev/app/package.json",
        "home/dev/app/node_modules/x",
    ]);
    let home = fixture.root().join("home");
    let plan = fixture.outside().join("plan.json");
    let plan_text = plan.to_str().expect("UTF-8");
    let run = |args: &[&str]| {
        let mut command = fixture.command(args);
        command.current_dir(&home).env("HOME", &home).env("USERPROFILE", &home);
        command.output().expect("clearcode runs")
    };
    let before = fixture.files();

    assert_eq!(run(&["clean", ".", "--apply"]).status.code(), Some(2));
    assert_eq!(run(&["clean", ".", "--save-plan", plan_text]).status.code(), Some(0));
    assert_eq!(run(&["apply", plan_text]).status.code(), Some(1));
    // Allowing the home directory, or anything around it, is refused.
    for root in [&home, &fixture.root(), &home.join(".bun"), &home.join("AppData")] {
        let config = fixture.safety_config(&[root]);
        let output = run(&["apply", plan_text, "--config", config.to_str().expect("UTF-8")]);
        assert_eq!(output.status.code(), Some(1), "{}", root.display());
        assert!(stderr(&output).contains("allowed root"), "{}", stderr(&output));
    }
    assert_eq!(fixture.files(), before);

    // A development directory that is listed explicitly still works, and only that.
    let config = fixture.safety_config(&[&home.join("dev")]);
    let output = run(&["apply", plan_text, "--config", config.to_str().expect("UTF-8")]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let expected: Vec<_> =
        before.into_iter().filter(|file| file != "home/dev/app/node_modules/x").collect();
    assert_eq!(fixture.files(), expected);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn protected_roots_are_refused() {
    let fixture = Fixture::isolated(MIXED);
    let plan = fixture.save_plan(&[]);
    let root = fixture.root();
    let filesystem = root.ancestors().last().expect("root").to_path_buf();
    let system = if cfg!(windows) { r"C:\Windows" } else { "/usr" };
    let home = std::env::home_dir().expect("home");
    for refused in [&filesystem, Path::new(system), &home, home.parent().expect("parent")] {
        assert_refused(&fixture, &plan, &[&root, refused], "allowed root");
    }
    fixture.write("x/.git/y/z", "x");
    assert_refused(&fixture, &plan, &[&root.join("x/.git/y")], "Git metadata");
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn edited_plans_cannot_reach_other_directories() {
    let fixture = Fixture::isolated(RUST);
    fixture.write("p/src/main.rs", "x");
    fs::create_dir(fixture.outside().join("target")).expect("directory");
    let root = fixture.root();
    let text = |path: PathBuf| path.to_str().expect("UTF-8").to_owned();
    let path = "/candidates/0/path";
    let project = text(root.join("p"));
    let traversal = format!("{project}{0}..{0}..{0}outside root", std::path::MAIN_SEPARATOR);
    for (pointer, value) in [
        (path, json!(traversal)),
        (path, json!(text(fixture.outside().join("target")))),
        (path, json!(project)),
        (path, json!(text(root.clone()))),
        ("/root", json!(text(root.join("missing")))),
        ("/kind", json!("other")),
        ("/generated_at", json!("")),
    ] {
        let plan = fixture.save_plan(&[]);
        alter(&plan, |plan| *plan.pointer_mut(pointer).expect("pointer") = value);
        assert_refused(&fixture, &plan, &[&root], "invalid cleanup plan");
        fs::remove_file(&plan).expect("plan");
    }
    let plan = fixture.save_plan(&[]);
    fs::write(&plan, "{ not json").expect("plan");
    assert_refused(&fixture, &plan, &[&root], "invalid cleanup plan");
    fs::remove_file(&plan).expect("plan");

    // Well-formed, but not an artifact: skipped by verification.
    let plan = fixture.save_plan(&[]);
    alter(&plan, |plan| plan["candidates"][0]["path"] = json!(text(root.join("p").join("src"))));
    let before = fixture.files();
    assert!(apply(&fixture, &plan, 2).contains("Skipped: 1"));
    assert_eq!(fixture.files(), before);
}

/// Plans the single candidate of a Rust project, applies `change`, then applies the plan.
fn skipped_after(files: &[&str], args: &[&str], change: impl FnOnce(&Fixture)) -> Fixture {
    let fixture = Fixture::isolated(RUST);
    for file in files {
        fixture.write(file, "x");
    }
    let plan = fixture.save_plan(args);
    change(&fixture);
    let before = fixture.files();
    let text = apply(&fixture, &plan, 2);
    assert!(text.contains("Removed: 0 | Failed: 0 | Skipped: 1"), "{text}");
    assert_eq!(fixture.files(), before);
    fixture
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn altered_candidates_are_skipped() {
    let remove = |fixture: &Fixture, file: &str| {
        fs::remove_file(fixture.root().join(file)).expect("remove");
    };
    skipped_after(&[], &[], |fixture| remove(fixture, "p/target/CACHEDIR.TAG"));
    skipped_after(&[], &[], |fixture| remove(fixture, "p/Cargo.toml"));
    skipped_after(&[], &[], |fixture| fixture.write("p/target/debug/.git/HEAD", "x"));
    skipped_after(&[], &[], |fixture| fixture.write("p/target/Cargo.toml", "x"));
    // Same name and content, but a different directory.
    skipped_after(&[], &[], |fixture| {
        let target = fixture.root().join("p/target");
        fs::rename(&target, fixture.root().join("p/old")).expect("rename");
        fixture.write("p/target/CACHEDIR.TAG", "x");
    });
    // Deleted and created again, which may reuse the same file number.
    skipped_after(&[], &[], |fixture| {
        fs::remove_dir_all(fixture.root().join("p/target")).expect("remove");
        fixture.write("p/target/CACHEDIR.TAG", "x");
    });
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn exclusions_stay_in_force_when_a_plan_is_applied() {
    // The excluded directory is moved into the artifact after planning.
    let fixture = Fixture::isolated(RUST);
    fixture.write("p/target/keep/x", "x");
    let plan = fixture.save_plan(&[]);
    let keep = fixture.root().join("p").join("target").join("keep");
    alter(&plan, |plan| plan["exclusions"] = json!([keep]));
    assert!(apply(&fixture, &plan, 2).contains("Skipped: 1"));
    assert!(keep.join("x").exists());
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn a_grown_artifact_is_still_removed() {
    let fixture = Fixture::isolated(RUST);
    let plan = fixture.save_plan(&[]);
    fixture.write("p/target/debug/new", "12345");
    assert!(apply(&fixture, &plan, 0).contains("Reclaimed: 7 B"));
    assert_eq!(fixture.files(), ["p/Cargo.toml"]);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn links_are_removed_without_touching_their_targets() {
    let fixture = Fixture::isolated(&["web/package.json", "web/node_modules/a/x", "shared/lib/x"]);
    let outside = fixture.outside().join("precious");
    fs::create_dir_all(outside.join("nested")).expect("directory");
    fs::write(outside.join("nested").join("file"), "keep").expect("file");
    let modules = fixture.root().join("web").join("node_modules");
    link_directory(&outside, &modules.join("top-level"));
    link_directory(&outside, &modules.join("a").join("deep"));
    link_directory(&fixture.root().join("shared"), &modules.join("a").join("internal"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(outside.join("nested/file"), modules.join("file")).expect("link");
        symlink("missing", modules.join("broken")).expect("link");
    }
    let plan = fixture.save_plan(&[]);
    apply(&fixture, &plan, 0);
    assert!(!modules.exists());
    assert_eq!(fs::read(outside.join("nested").join("file")).expect("target"), b"keep");
    assert_eq!(fixture.files(), ["shared/lib/x", "web/package.json"]);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn replacing_a_directory_with_a_link_does_not_redirect_removal() {
    for name in ["p/target", "p"] {
        let fixture = Fixture::isolated(RUST);
        let plan = fixture.save_plan(&[]);
        let original = fixture.root().join(name);
        let moved = fixture.outside().join("moved");
        fs::rename(&original, &moved).expect("rename");
        link_directory(&moved, &original);
        assert!(apply(&fixture, &plan, 2).contains("Skipped: 1"), "{name}");
        assert!(original.join("CACHEDIR.TAG").exists() || original.join("target/debug/x").exists());
    }
    // The scan root itself.
    let fixture = Fixture::isolated(RUST);
    let scan_root = fixture.root().join("p");
    let plan = fixture.outside().join("plan.json");
    let saved =
        fixture.run(&["clean", "p", "--save-plan", plan.to_str().expect("UTF-8")]).status.code();
    assert_eq!(saved, Some(0));
    let moved = fixture.outside().join("moved");
    fs::rename(&scan_root, &moved).expect("rename");
    link_directory(&moved, &scan_root);
    assert_refused(&fixture, &plan, &[&fixture.root()], "link or path alias");
    assert!(moved.join("target/debug/x").exists());
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn an_allowed_link_authorizes_only_its_resolved_target() {
    let fixture = Fixture::isolated(RUST);
    let plan = fixture.save_plan(&[]);
    let link = fixture.outside().join("link");
    // A link to somewhere else does not authorize this fixture.
    link_directory(&fixture.outside(), &link);
    assert_refused(&fixture, &plan, &[&link], "not strictly inside");
    // A link to a protected directory is refused for what it resolves to. Windows has a dedicated
    // rule for its system directory, which is checked before the general protected directories.
    let link = fixture.outside().join("system");
    let (system, reason) = if cfg!(windows) {
        (r"C:\Windows", "is inside a Windows system directory")
    } else {
        ("/usr", "is inside the protected directory /usr")
    };
    link_directory(Path::new(system), &link);
    assert_refused(&fixture, &plan, &[&fixture.root(), &link], reason);
}

/// The test script mounts one volume inside another on the same filesystem, like a bind mount.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn mounts_inside_an_allowed_root_are_not_crossed() {
    let fixture = Fixture::isolated(&[]);
    let projects = PathBuf::from(
        std::env::var("CLEARCODE_TEST_MOUNT").expect("CLEARCODE_TEST_MOUNT is set by the script"),
    );
    let inside = projects.join("app/node_modules/x");
    assert!(inside.exists(), "the script prepares a project with a mounted node_modules");
    let plan = fixture.outside().join("plan.json");
    let args =
        ["clean", projects.to_str().expect("UTF-8"), "--save-plan", plan.to_str().expect("UTF-8")];
    assert_eq!(fixture.run(&args).status.code(), Some(0));
    let saved: Value = serde_json::from_slice(&fs::read(&plan).expect("plan")).expect("JSON");
    assert_eq!(saved["candidates"].as_array().map(Vec::len), Some(1), "mounts share a device");
    let output = apply_with(&fixture, &plan, &[&projects]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stdout(&output).contains("mount point"), "{}", stdout(&output));
    assert!(inside.exists());
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn artifacts_that_became_unreadable_are_left_alone_and_others_are_cleaned() {
    let fixture = Fixture::isolated(&[
        "a/Cargo.toml",
        "a/target/CACHEDIR.TAG",
        "a/target/locked/x",
        "b/Cargo.toml",
        "b/target/CACHEDIR.TAG",
    ]);
    let plan = fixture.save_plan(&[]);
    let locked = fixture.root().join("a").join("target").join("locked");
    assert!(deny_listing(&locked), "these tests must not run as an unrestricted user");
    let output = apply_with(&fixture, &plan, &[&fixture.root()]);
    allow_listing(&locked);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        fixture.files(),
        ["a/Cargo.toml", "a/target/CACHEDIR.TAG", "a/target/locked/x", "b/Cargo.toml"]
    );
}

/// Makes removal of one nested file fail while leaving everything readable.
struct Undeletable {
    #[cfg(windows)]
    _handle: fs::File,
    #[cfg(unix)]
    directory: PathBuf,
}

impl Undeletable {
    fn new(file: &Path) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            let options = &mut fs::OpenOptions::new();
            let handle = options.read(true).share_mode(FILE_SHARE_READ).open(file).expect("open");
            Self { _handle: handle }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let directory = file.parent().expect("parent").to_path_buf();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o555)).expect("mode");
            Self { directory }
        }
    }
}

#[cfg(unix)]
impl Drop for Undeletable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o755));
    }
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn failed_removals_are_reported_and_can_be_resumed() {
    let fixture = Fixture::isolated(&["Cargo.toml", "target/CACHEDIR.TAG", "target/other/x"]);
    fixture.write("target/debug/busy", "12345");
    let plan = fixture.save_plan(&[]);
    let guard = Undeletable::new(&fixture.root().join("target").join("debug").join("busy"));
    let text = apply(&fixture, &plan, 2);
    assert!(text.contains("FAILED: "), "{text}");
    assert!(text.contains("busy: "), "{text}");
    assert!(text.contains("Reclaimed: 1 B"), "{text}");
    // Evidence is kept until the end, so the same plan can finish the job.
    assert_eq!(fixture.files(), ["Cargo.toml", "target/CACHEDIR.TAG", "target/debug/busy"]);
    drop(guard);
    apply(&fixture, &plan, 0);
    assert_eq!(fixture.files(), ["Cargo.toml"]);
}

mod native {
    //! Native execution is not reachable from the command line. Its retained implementation is
    //! exercised through the library with fake tools.

    use super::*;
    use clearcode::cleanup::Status;
    use clearcode::config::Config;
    use clearcode::discovery::Progress;
    use clearcode::native::{OperationOutcome, Plan, run_all};
    use clearcode::scan::{ScanRequest, Scanner};

    /// Installs a fake `mvn` running `action`, given as (Windows batch, POSIX shell).
    fn install(fixture: &Fixture, action: (&str, &str)) {
        let directory = fixture.tools();
        fs::create_dir_all(&directory).expect("directory");
        #[cfg(windows)]
        fs::write(directory.join("mvn.cmd"), format!("@echo off\r\n{}\r\n", action.0))
            .expect("script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = directory.join("mvn");
            fs::write(&path, format!("#!/bin/sh\n{}\n", action.1)).expect("script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("mode");
        }
    }

    fn run(fixture: &Fixture) -> OperationOutcome {
        let request = ScanRequest { root: fixture.root(), measure: true, ..ScanRequest::default() };
        let config = Config::default();
        let scanner = Scanner::new(&request, &config).expect("scanner");
        let result = scanner.scan(&Progress::default()).expect("scan");
        let plan = Plan::new(&result).expect("plan");
        let mut outcomes = run_all(&scanner, &plan, fixture.tools().as_os_str());
        assert_eq!(outcomes.len(), 1);
        outcomes.remove(0)
    }

    #[test]
    #[ignore = "destructive: run only in an isolated environment"]
    fn outcomes_reflect_what_the_tool_did() {
        let fixture = Fixture::isolated(&["my app/pom.xml", "my app/target/maven-status/x"]);
        let missing = run(&fixture);
        assert_eq!(missing.outcome.status, Status::Failed);
        assert!(missing.outcome.messages[0].contains("'mvn' was not found"));

        install(&fixture, ("echo broken build& exit /b 3", "echo broken build; exit 3"));
        let failed = run(&fixture);
        assert_eq!(failed.outcome.status, Status::Failed);
        assert!(failed.outcome.messages[0].contains("broken build"));

        install(&fixture, ("exit /b 0", "exit 0"));
        let idle = run(&fixture);
        assert_eq!(idle.outcome.status, Status::Done);
        assert_eq!(idle.remaining.len(), 1);

        install(&fixture, ("rmdir /s /q target", "/bin/rm -r target"));
        let done = run(&fixture);
        assert_eq!(done.outcome.reclaimed, Some(1));
        assert!(done.remaining.is_empty());
        assert_eq!(fixture.files(), ["my app/pom.xml"]);
    }
}
