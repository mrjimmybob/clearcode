//! Tests that remove files with the production executable.
//!
//! NEVER RUN THESE ON A REAL MACHINE. Use `scripts/test-linux-isolated.sh` or
//! `scripts/test-windows-sandbox.ps1`. They are ignored by default, and even when requested they
//! panic before creating anything unless a container, Windows Sandbox or disposable VM is detected.
//!
//! The executable has no test mode. Every test authorizes its own temporary directory through a
//! generated configuration file, and every project it cleans through its own `.clearcode` policy,
//! exactly as a user would.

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

/// The MIXED fixture with permission to clean both of its projects.
fn mixed() -> Fixture {
    let fixture = Fixture::isolated(MIXED);
    fixture.permit(&["app", "web"]);
    fixture
}

/// The RUST fixture with permission to clean its project.
fn rust() -> Fixture {
    let fixture = Fixture::isolated(RUST);
    fixture.permit(&["p"]);
    fixture
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn applying_removes_exactly_the_planned_directories() {
    let fixture = mixed();
    let plan = fixture.save_plan(&[]);
    // An artifact that appears after planning is never picked up.
    fixture.write("late/Cargo.toml", "x");
    fixture.write("late/target/CACHEDIR.TAG", "x");
    let text = apply(&fixture, &plan, 0);
    assert_eq!(
        fixture.files(),
        [
            "app/.clearcode",
            "app/Cargo.toml",
            "app/src/main.rs",
            "late/Cargo.toml",
            "late/target/CACHEDIR.TAG",
            "tools/bin/run",
            "web/.clearcode",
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
    let fixture = mixed();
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
    let fixture = mixed();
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
    // Project policies permit everything here, so only the other safeguards stand in the way.
    fixture.permit(&[
        "home/.bun/install/global",
        "home/.vscode/extensions/y",
        "home/AppData/Local/Programs/app",
        "home/dev/app",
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
    let fixture = mixed();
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
    let fixture = rust();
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
    let fixture = rust();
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

/// Like [`skipped_after`], and requires the skip to be for lack of permission.
fn refused_after(change: impl FnOnce(&Fixture)) {
    let fixture = rust();
    let plan = fixture.save_plan(&[]);
    change(&fixture);
    let before = fixture.files();
    let text = apply(&fixture, &plan, 2);
    assert!(text.contains("Removed: 0 | Failed: 0 | Skipped: 1"), "{text}");
    assert!(text.contains("no cleanup permission"), "{text}");
    assert_eq!(fixture.files(), before);
    assert!(fixture.root().join("p/target/debug/x").exists());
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
    let fixture = rust();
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
    let fixture = rust();
    let plan = fixture.save_plan(&[]);
    fixture.write("p/target/debug/new", "12345");
    assert!(apply(&fixture, &plan, 0).contains("Reclaimed: 7 B"));
    assert_eq!(fixture.files(), ["p/.clearcode", "p/Cargo.toml"]);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn links_are_removed_without_touching_their_targets() {
    let fixture = Fixture::isolated(&["web/package.json", "web/node_modules/a/x", "shared/lib/x"]);
    fixture.permit(&["web"]);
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
    assert_eq!(fixture.files(), ["shared/lib/x", "web/.clearcode", "web/package.json"]);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn replacing_a_directory_with_a_link_does_not_redirect_removal() {
    for name in ["p/target", "p"] {
        let fixture = rust();
        let plan = fixture.save_plan(&[]);
        let original = fixture.root().join(name);
        let moved = fixture.outside().join("moved");
        fs::rename(&original, &moved).expect("rename");
        link_directory(&moved, &original);
        assert!(apply(&fixture, &plan, 2).contains("Skipped: 1"), "{name}");
        assert!(original.join("CACHEDIR.TAG").exists() || original.join("target/debug/x").exists());
    }
    // The scan root itself.
    let fixture = rust();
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
    let fixture = rust();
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
    fs::write(projects.join("app/.clearcode"), "cleanup = true\n").expect("policy");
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
    fixture.permit(&["a", "b"]);
    let plan = fixture.save_plan(&[]);
    let locked = fixture.root().join("a").join("target").join("locked");
    assert!(deny_listing(&locked), "these tests must not run as an unrestricted user");
    let output = apply_with(&fixture, &plan, &[&fixture.root()]);
    allow_listing(&locked);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        fixture.files(),
        [
            "a/.clearcode",
            "a/Cargo.toml",
            "a/target/CACHEDIR.TAG",
            "a/target/locked/x",
            "b/.clearcode",
            "b/Cargo.toml"
        ]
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
    fixture.permit(&[""]);
    fixture.write("target/debug/busy", "12345");
    let plan = fixture.save_plan(&[]);
    let guard = Undeletable::new(&fixture.root().join("target").join("debug").join("busy"));
    let text = apply(&fixture, &plan, 2);
    assert!(text.contains("FAILED: "), "{text}");
    assert!(text.contains("busy: "), "{text}");
    assert!(text.contains("Reclaimed: 1 B"), "{text}");
    // Evidence is kept until the end, so the same plan can finish the job.
    assert_eq!(
        fixture.files(),
        [".clearcode", "Cargo.toml", "target/CACHEDIR.TAG", "target/debug/busy"]
    );
    drop(guard);
    apply(&fixture, &plan, 0);
    assert_eq!(fixture.files(), [".clearcode", "Cargo.toml"]);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn project_policies_are_read_again_before_removal() {
    let policy = |content: &'static str| move |fixture: &Fixture| fixture.policy(&["p"], content);
    refused_after(|fixture| fs::remove_file(fixture.root().join("p/.clearcode")).expect("remove"));
    refused_after(policy(""));
    refused_after(policy("cleanup = false\n"));
    refused_after(policy("exclude_artifacts = true\n"));
    refused_after(policy("cleanup = \"true\"\n"));
    refused_after(policy("cleanup = 1\n"));
    refused_after(policy("cleanup = true\nforce = true\n"));
    refused_after(policy("cleanup = true\n[extra]\n"));
    refused_after(policy("cleanup = tru"));
    refused_after(|fixture| {
        let path = fixture.root().join("p/.clearcode");
        fs::remove_file(&path).expect("remove");
        fs::create_dir(&path).expect("directory");
    });
    // A second name for a permitting file elsewhere grants nothing.
    refused_after(|fixture| {
        let path = fixture.root().join("p/.clearcode");
        let elsewhere = fixture.outside().join("permitting");
        fs::write(&elsewhere, "cleanup = true\n").expect("file");
        fs::remove_file(&path).expect("remove");
        fs::hard_link(&elsewhere, &path).expect("hard link");
    });
    #[cfg(unix)]
    refused_after(|fixture| {
        let path = fixture.root().join("p/.clearcode");
        let elsewhere = fixture.outside().join("permitting");
        fs::write(&elsewhere, "cleanup = true\n").expect("file");
        fs::remove_file(&path).expect("remove");
        std::os::unix::fs::symlink(&elsewhere, &path).expect("link");
    });
    #[cfg(unix)]
    refused_after(|fixture| {
        use std::os::unix::fs::PermissionsExt;
        let path = fixture.root().join("p/.clearcode");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("mode");
    });
}

/// A plan written by a version without project policies looks exactly like a current one, so
/// one made before any policy existed stands for it.
#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn plans_made_before_policies_existed_remove_nothing() {
    let fixture = mixed();
    let plan = fixture.save_plan(&[]);
    let saved: Value = serde_json::from_slice(&fs::read(&plan).expect("plan")).expect("JSON");
    assert_eq!(saved["candidates"].as_array().map(Vec::len), Some(2));
    for project in ["app", "web"] {
        fs::remove_file(fixture.root().join(project).join(".clearcode")).expect("remove");
    }
    let before = fixture.files();
    let text = apply(&fixture, &plan, 2);
    assert!(text.contains("Removed: 0 | Failed: 0 | Skipped: 2"), "{text}");
    assert_eq!(text.matches("no cleanup permission").count(), 2, "{text}");
    assert_eq!(fixture.files(), before);
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn granting_permission_later_does_not_extend_a_plan() {
    let fixture = rust();
    fixture.write("q/Cargo.toml", "x");
    fixture.write("q/target/CACHEDIR.TAG", "x");
    let plan = fixture.save_plan(&[]);
    fixture.permit(&["q"]);
    assert!(apply(&fixture, &plan, 0).contains("Removed: 1 | Failed: 0 | Skipped: 0"));
    assert!(!fixture.root().join("p/target").exists());
    assert!(fixture.root().join("q/target/CACHEDIR.TAG").exists());
}

#[test]
#[ignore = "destructive: run only in an isolated environment"]
fn cleanup_permission_belongs_to_the_owning_project() {
    let fixture = rust();
    for file in [
        "p/sub/Cargo.toml",
        "p/sub/target/CACHEDIR.TAG",
        "q/Cargo.toml",
        "q/target/CACHEDIR.TAG",
        "q/sub/Cargo.toml",
        "q/sub/target/CACHEDIR.TAG",
    ] {
        fixture.write(file, "x");
    }
    // Not inherited by `p/sub`; and `q/sub` permits cleanup although its parent refuses.
    fixture.policy(&["q"], "cleanup = false\n");
    fixture.permit(&["q/sub"]);
    let plan = fixture.save_plan(&[]);
    let saved: Value = serde_json::from_slice(&fs::read(&plan).expect("plan")).expect("JSON");
    assert_eq!(fixture.relative(&saved, "candidates"), ["p/target", "q/sub/target"]);
    apply(&fixture, &plan, 0);
    assert!(!fixture.root().join("p/target").exists());
    assert!(!fixture.root().join("q/sub/target").exists());
    assert!(fixture.root().join("p/sub/target/CACHEDIR.TAG").exists());
    assert!(fixture.root().join("q/target/CACHEDIR.TAG").exists());
}

mod setup {
    //! `setup` replaces policy files, so it runs only where `apply` may run.

    use super::*;

    const KEEP: &str = "cleanup = false\nexclude_artifacts = true\n";
    const CLEAN: &str = "cleanup = true\nexclude_artifacts = true\n";
    const BACKUP: &str = "cleanup = false\nexclude_artifacts = false\n";
    const PROJECTS: [&str; 3] = ["app", "app/crates/x", "web"];

    fn setup(fixture: &Fixture, args: &[&str], code: i32) -> String {
        let output = fixture.run(&[&["setup"], args].concat());
        let text = stdout(&output) + &stderr(&output);
        assert_eq!(output.status.code(), Some(code), "{text}");
        text
    }

    fn policies(fixture: &Fixture) -> Vec<String> {
        PROJECTS
            .iter()
            .map(|project| {
                let path = fixture.root().join(project).join(".clearcode");
                fs::read_to_string(path).expect("policy")
            })
            .collect()
    }

    #[test]
    #[ignore = "destructive: run only in an isolated environment"]
    fn every_mode_writes_one_policy_per_project_and_nothing_else() {
        let fixture = Fixture::isolated(MIXED);
        fixture.write("app/crates/x/Cargo.toml", "x");
        // A manifest inside an artifact is not a project and gets no policy.
        fixture.write("app/target/package/y/Cargo.toml", "x");
        let root = fixture.root();
        let root = root.to_str().expect("UTF-8");
        let mut expected = fixture.files();
        expected.extend(PROJECTS.iter().map(|project| format!("{project}/.clearcode")));
        expected.sort();

        assert!(setup(&fixture, &[root], 0).contains("Created: 3 | Updated: 0 | Unchanged: 0"));
        assert_eq!(fixture.files(), expected);
        assert_eq!(policies(&fixture), [KEEP; 3]);
        assert!(setup(&fixture, &[root, "--keep"], 0).contains("Unchanged: 3 | Failed: 0"));

        // Existing policies are replaced, whatever they said, without confirmation.
        fixture.policy(&["web"], "not = [valid");
        fixture.policy(&["app/crates/x"], "cleanup = true\n# mine\n");
        assert!(setup(&fixture, &[root, "--clean"], 0).contains("Updated: 3"));
        assert_eq!(policies(&fixture), [CLEAN; 3]);
        assert!(setup(&fixture, &[root, "--backup"], 0).contains("Updated: 3"));
        assert_eq!(policies(&fixture), [BACKUP; 3]);
        // Build data is untouched throughout.
        assert_eq!(fixture.files(), expected);

        let report = fixture.json(&["projects"], 0);
        for project in report["projects"].as_array().expect("array") {
            assert_eq!(project["policy"]["status"], "configured");
            assert_eq!(project["policy"]["exclude_artifacts"], false);
        }
    }

    #[test]
    #[ignore = "destructive: run only in an isolated environment"]
    fn selections_and_invalid_arguments() {
        let fixture = Fixture::isolated(MIXED);
        let root = fixture.root();
        let root = root.to_str().expect("UTF-8");
        let before = fixture.files();
        // The path is required and the modes exclude each other.
        setup(&fixture, &[], 2);
        setup(&fixture, &[root, "--clean", "--keep"], 2);
        setup(&fixture, &[root, "--clean", "--backup"], 2);
        assert_eq!(fixture.files(), before);

        setup(&fixture, &[root, "--clean", "--exclude", "web"], 0);
        assert!(fixture.root().join("app/.clearcode").exists());
        assert!(!fixture.root().join("web/.clearcode").exists());
        setup(&fixture, &[root, "--clean", "--language", "javascript"], 0);
        assert!(fixture.root().join("web/.clearcode").exists());
    }

    #[test]
    #[ignore = "destructive: run only in an isolated environment"]
    fn unsafe_policy_entries_are_not_replaced() {
        let fixture = Fixture::isolated(&["a/Cargo.toml", "b/Cargo.toml", "c/Cargo.toml"]);
        fs::create_dir(fixture.root().join("a/.clearcode")).expect("directory");
        let elsewhere = fixture.outside().join("keep");
        fs::write(&elsewhere, "keep").expect("file");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, fixture.root().join("b/.clearcode")).expect("link");
        let root = fixture.root();
        let text = setup(&fixture, &[root.to_str().expect("UTF-8"), "--clean"], 2);
        assert!(text.contains("FAILED"), "{text}");
        assert!(fixture.root().join("a/.clearcode").is_dir());
        assert_eq!(fs::read_to_string(&elsewhere).expect("file"), "keep");
        #[cfg(unix)]
        assert!(fixture.root().join("b/.clearcode").symlink_metadata().expect("link").is_symlink());
        assert_eq!(fs::read_to_string(fixture.root().join("c/.clearcode")).expect("policy"), CLEAN);
    }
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
        fixture.permit(&["my app"]);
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
        assert_eq!(fixture.files(), ["my app/.clearcode", "my app/pom.xml"]);
    }

    #[test]
    #[ignore = "destructive: run only in an isolated environment"]
    fn tools_do_not_run_without_permission() {
        let fixture = Fixture::isolated(&["my app/pom.xml", "my app/target/maven-status/x"]);
        install(&fixture, ("rmdir /s /q target", "/bin/rm -r target"));
        let request = ScanRequest { root: fixture.root(), measure: true, ..ScanRequest::default() };
        let config = Config::default();
        let scanner = Scanner::new(&request, &config).expect("scanner");
        let result = scanner.scan(&Progress::default()).expect("scan");
        // Unconfigured projects are not planned at all.
        assert!(Plan::new(&result).expect("plan").operations.is_empty());

        // Planned with permission, which is withdrawn before the tool would run.
        fixture.permit(&["my app"]);
        let result = scanner.scan(&Progress::default()).expect("scan");
        let plan = Plan::new(&result).expect("plan");
        fixture.policy(&["my app"], "cleanup = false\n");
        let outcomes = run_all(&scanner, &plan, fixture.tools().as_os_str());
        assert_eq!(outcomes[0].outcome.status, Status::Skipped);
        assert!(fixture.root().join("my app/target/maven-status/x").exists());
    }
}
