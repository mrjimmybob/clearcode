//! End-to-end tests of cleanup previews, saved plans and exclusion exports.
//!
//! Nothing here runs `clearcode apply`, so these tests are safe on any machine.

mod common;

use std::fs;
use std::path::PathBuf;

use common::{Fixture, MIXED, allow_listing, deny_listing, stderr, stdout};
use serde_json::Value;

fn clean(fixture: &Fixture, args: &[&str], code: i32) -> String {
    let output = fixture.run(&[&["clean"], args].concat());
    assert_eq!(output.status.code(), Some(code), "{}{}", stdout(&output), stderr(&output));
    stdout(&output)
}

#[test]
fn previews_change_nothing() {
    let fixture = Fixture::new(MIXED);
    let before = fixture.snapshot();
    for args in [&[][..], &["--verbose"], &["--method", "native"], &["--language", "rust"]] {
        let text = clean(&fixture, args, 0);
        assert!(text.contains("Preview only."), "{text}");
        assert!(text.contains("target"), "{text}");
        assert_eq!(fixture.snapshot(), before, "{args:?}");
    }
}

#[test]
fn previews_explain_missing_authorization() {
    let fixture = Fixture::new(MIXED);
    let note = |config: &str| {
        fixture.user_config(config);
        stderr(&fixture.run(&["clean"]))
    };
    assert!(note("").contains("does not permit cleanup"));
    let quoted = |path: PathBuf| format!("[safety]\nallowed_roots = ['{}']", path.display());
    assert_eq!(note(&quoted(fixture.root())), "");
    assert!(note(&quoted(fixture.outside())).contains("2 candidates are outside"));
}

#[test]
fn a_plan_records_exactly_the_previewed_candidates() {
    let fixture = Fixture::new(MIXED);
    let before = fixture.files();
    let plan = fixture.save_plan(&["--language", "rust", "--exclude", "web"]);
    assert_eq!(fixture.files(), before);

    let plan: Value = serde_json::from_slice(&fs::read(plan).expect("plan")).expect("JSON");
    assert_eq!(plan["kind"], "clearcode-cleanup-plan");
    assert_eq!(plan["schema_version"], 1);
    assert!(plan["generated_at"].as_str().expect("time").ends_with('Z'));
    assert_eq!(fixture.relative(&plan, "candidates"), ["app/target"]);
    let candidate = &plan["candidates"][0];
    assert!(candidate["project"].as_str().expect("project").ends_with("app"));
    assert_eq!(candidate["reasons"][0], "Cargo.toml");
    assert!(candidate["identity"]["index"].as_u64().is_some());
    assert!(plan["exclusions"][0].as_str().expect("exclusion").ends_with("web"));
}

#[test]
fn plans_replace_only_other_plans() {
    let fixture = Fixture::new(MIXED);
    let plan = fixture.save_plan(&[]);
    fixture.save_plan(&[]);
    fs::write(&plan, "my notes").expect("file");
    clean(&fixture, &["--save-plan", plan.to_str().expect("UTF-8")], 1);
    assert_eq!(fs::read(&plan).expect("file"), b"my notes");
}

#[test]
fn a_mistyped_exclusion_prevents_saving() {
    let fixture = Fixture::new(MIXED);
    let plan = fixture.outside().join("plan.json");
    let plan_text = plan.to_str().expect("UTF-8");
    clean(&fixture, &["--exclude", "wbe", "--save-plan", plan_text], 1);
    clean(&fixture, &["--method", "native", "--save-plan", plan_text], 1);
    assert!(!plan.exists());
}

#[test]
fn protected_locations_never_enter_a_plan() {
    let fixture = Fixture::new(&[
        "home/.vscode/extensions/x/package.json",
        "home/.vscode/extensions/x/node_modules/y",
        "home/AppData/Local/Programs/app/package.json",
        "home/AppData/Local/Programs/app/node_modules/y",
        "home/dev/app/package.json",
        "home/dev/app/node_modules/y",
        "Program Files/app/package.json",
        "Program Files/app/node_modules/y",
    ]);
    // Scanning stays unrestricted.
    assert_eq!(fixture.candidates(&[]).len(), 4);
    let home = fixture.root().join("home");
    let plan = fixture.outside().join("plan.json");
    let output = fixture
        .command(&["clean", "--verbose", "--save-plan", plan.to_str().expect("UTF-8")])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .expect("clearcode runs");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output).matches("not a candidate: is inside").count(), 3);
    let plan: Value = serde_json::from_slice(&fs::read(plan).expect("plan")).expect("JSON");
    assert_eq!(fixture.relative(&plan, "candidates"), ["home/dev/app/node_modules"]);
}

/// A Unix domain socket file on Windows is a reparse point that is neither a link nor a junction.
#[cfg(windows)]
#[test]
fn unknown_reparse_points_protect_a_candidate() {
    let fixture = Fixture::new(&["package.json", "node_modules/a/x"]);
    let socket = fixture.root().join("node_modules").join("s");
    let script = format!(
        "$ErrorActionPreference='Stop'; $s=[Net.Sockets.Socket]::new('Unix','Stream',0); \
         Set-Location -LiteralPath '{}'; \
         $s.Bind([Net.Sockets.UnixDomainSocketEndPoint]::new('s'))",
        socket.parent().expect("parent").display()
    );
    let created = std::process::Command::new("pwsh")
        .current_dir(socket.parent().expect("parent"))
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .is_ok_and(|output| output.status.success());
    if !created || fs::symlink_metadata(&socket).is_err() {
        eprintln!("skipped: could not create a Unix socket with PowerShell 7");
        return;
    }
    let report = fixture.scan(&[]);
    assert_eq!(report["totals"]["candidates"], 0);
    let categories: Vec<_> =
        report["skipped"].as_array().expect("array").iter().map(|n| &n["category"]).collect();
    assert_eq!(categories, ["protected", "reparse-point"]);
}

mod native {
    use super::*;

    #[test]
    fn previews_show_commands_without_running_them() {
        let fixture = Fixture::new(&[
            "rs/Cargo.toml",
            "rs/target/CACHEDIR.TAG",
            "net/a.csproj",
            "net/obj/project.assets.json",
            "mvn/pom.xml",
            "mvn/target/maven-status/x",
            "js/package.json",
            "js/node_modules/a/x",
        ]);
        let before = fixture.snapshot();
        let text = clean(&fixture, &["--method", "native"], 0);
        for expected in [
            "run: cargo clean --manifest-path",
            "run: dotnet clean",
            "run: mvn clean",
            "native cleanup is not supported for this artifact",
            "Running native commands is disabled",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert_eq!(fixture.snapshot(), before);
    }

    #[test]
    fn projects_with_protected_paths_or_outside_outputs_are_not_planned() {
        let fixture = Fixture::new(&["a/pom.xml", "a/target/maven-status/x", "a/docs/x"]);
        let text = clean(&fixture, &["--method", "native", "--exclude", "a/docs"], 0);
        assert!(text.contains("protected path: docs"), "{text}");
        fixture.write("a/pom.xml", "<build><directory>../../elsewhere</directory></build>");
        let text = clean(&fixture, &["--method", "native"], 0);
        assert!(text.contains("outside the scan root"), "{text}");
        assert!(!text.contains("run: "), "{text}");
    }

    #[test]
    fn cmake_requires_a_cache_made_for_this_location() {
        let fixture = Fixture::new(&["CMakeLists.txt", "build/CMakeFiles/x"]);
        let root = fixture.root();
        let cache = |build: PathBuf| {
            format!(
                "CMAKE_CACHEFILE_DIR:INTERNAL={}\nCMAKE_HOME_DIRECTORY:INTERNAL={}\n",
                build.display(),
                root.display()
            )
        };
        fixture.write("build/CMakeCache.txt", &cache(fixture.outside()));
        let text = clean(&fixture, &["--method", "native"], 0);
        assert!(text.contains("another build directory"), "{text}");
        fixture.write("build/CMakeCache.txt", &cache(root.join("build")));
        let text = clean(&fixture, &["--method", "native"], 0);
        assert!(text.contains("run: cmake --build"), "{text}");
    }
}

mod exclusions {
    use super::*;

    const PROJECTS: &[&str] =
        &["a b/Cargo.toml", "a b/target/CACHEDIR.TAG", "ñ/package.json", "ñ/node_modules/x/y"];

    fn native(fixture: &Fixture, relative: &str) -> String {
        let report = fixture.json(&["projects"], 0);
        let root = PathBuf::from(report["root"].as_str().expect("root"));
        let path = relative.split('/').fold(root, |path, part| path.join(part));
        path.to_str().expect("UTF-8").to_owned()
    }

    fn export(fixture: &Fixture, args: &[&str]) -> String {
        let output = fixture.run(&[&["exclusions"], args].concat());
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        stdout(&output)
    }

    #[test]
    fn formats_list_the_same_directories() {
        let fixture = Fixture::new(PROJECTS);
        let before = fixture.snapshot();
        let (target, modules) =
            (native(&fixture, "a b/target"), native(&fixture, "ñ/node_modules"));
        assert_eq!(export(&fixture, &[]), format!("{target}\n{modules}\n"));
        assert_eq!(
            export(&fixture, &["--format", "robocopy"]),
            format!("/XD \"{target}\" \"{modules}\"\n")
        );
        let json: Value =
            serde_json::from_str(&export(&fixture, &["--format", "json"])).expect("JSON");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["complete"], true);
        assert_eq!(json["candidates"][0]["path"], target.as_str());
        assert_eq!(json["candidates"][0]["artifact"], "target");
        assert_eq!(export(&fixture, &["--language", "rust"]), format!("{target}\n"));
        assert_eq!(fixture.snapshot(), before);
    }

    #[test]
    fn empty_selections_are_empty() {
        let fixture = Fixture::new(&["x"]);
        assert_eq!(export(&fixture, &[]), "");
        assert_eq!(export(&fixture, &["--format", "robocopy"]), "");
    }

    #[test]
    fn files_are_replaced_only_by_complete_exports() {
        let fixture = Fixture::new(PROJECTS);
        let file = fixture.outside().join("out.txt");
        let name = file.to_str().expect("UTF-8");
        fs::write(&file, "old").expect("file");
        assert_eq!(export(&fixture, &["--output", name]), "");
        let content = fs::read_to_string(&file).expect("export");
        assert_eq!(content.lines().count(), 2);

        let locked = fixture.root().join("ñ").join("node_modules").join("x");
        if deny_listing(&locked) {
            let run = |args: &[&str]| fixture.run(&[&["exclusions"], args].concat());
            let outputs = [
                run(&[]),
                run(&["--format", "robocopy"]),
                run(&["--output", name]),
                run(&["--format", "json", "--output", name]),
            ];
            let json = run(&["--format", "json"]);
            allow_listing(&locked);
            for output in outputs {
                assert_eq!(output.status.code(), Some(2));
                assert!(output.stdout.is_empty());
            }
            assert_eq!(fs::read_to_string(&file).expect("export"), content);
            assert_eq!(json.status.code(), Some(2));
            let json: Value = serde_json::from_slice(&json.stdout).expect("JSON");
            assert_eq!(json["complete"], false);
        }
        allow_listing(&locked);
        let missing = fixture.outside().join("missing").join("x");
        let output = fixture.run(&["exclusions", "--output", missing.to_str().expect("UTF-8")]);
        assert_eq!(output.status.code(), Some(1));
        let leftovers = fs::read_dir(fixture.outside()).expect("directory").count();
        assert_eq!(leftovers, 1, "temporary files were left behind");
    }

    #[test]
    fn long_or_unsafe_robocopy_fragments_are_not_silent() {
        let fixture = Fixture::new(&[]);
        for index in 0..60 {
            let name = format!("{index:02}{}", "d".repeat(100));
            fixture.write(&format!("{name}/package.json"), "{}");
            fixture.write(&format!("{name}/node_modules/"), "");
        }
        let output = fixture.run(&["exclusions", "--format", "robocopy"]);
        assert_eq!(output.status.code(), Some(0));
        assert!(stderr(&output).contains("too long"));
        assert_eq!(stdout(&output).matches("node_modules").count(), 60);

        let fixture = Fixture::new(&["100%/package.json", "100%/node_modules/x"]);
        let output = fixture.run(&["exclusions", "--format", "robocopy"]);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(export(&fixture, &[]).contains("100%"));
    }
}
