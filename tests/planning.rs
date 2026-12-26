//! End-to-end tests of cleanup previews, saved plans, project policies and exclusion lists.
//!
//! Nothing here runs `clearcode apply` or `clearcode setup`, so these tests are safe on any
//! machine. Policy files are written by the tests themselves, into their own fixtures.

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
    fixture.permit(&["app", "web"]);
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
    fixture.permit(&["app", "web"]);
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
    fixture.permit(&[
        "home/.vscode/extensions/x",
        "home/AppData/Local/Programs/app",
        "home/dev/app",
        "Program Files/app",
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
    assert_eq!(stdout(&output).matches("[retained: is inside").count(), 3);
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
        fixture.permit(&["rs", "net", "mvn", "js"]);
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
        fixture.permit(&["a"]);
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
        fixture.permit(&[""]);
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

mod policies {
    use super::*;

    fn policy_of<'a>(report: &'a Value, fixture: &Fixture, project: &str) -> &'a Value {
        let projects = report["projects"].as_array().expect("array");
        let relative = fixture.relative(report, "projects");
        let index = relative.iter().position(|path| path == project).expect("project");
        &projects[index]["policy"]
    }

    #[test]
    fn projects_report_their_effective_policies() {
        let fixture = Fixture::new(&[
            "none/Cargo.toml",
            "empty/Cargo.toml",
            "b/Cargo.toml",
            "b/n/Cargo.toml",
            "b/own/Cargo.toml",
            "bad/Cargo.toml",
            "bad/n/Cargo.toml",
        ]);
        fixture.policy(&["empty"], "");
        fixture.policy(&["b"], "cleanup = true\nexclude_artifacts = false\n");
        fixture.policy(&["b/own"], "cleanup = false\n");
        fixture.policy(&["bad"], "cleanup = yes\n");
        // An invalid policy is an error: the result is complete only in a conservative sense.
        let report = fixture.json(&["projects"], 2);
        let policy = |project| policy_of(&report, &fixture, project);
        assert_eq!(policy("none")["status"], "unconfigured");
        assert_eq!(policy("none")["exclude_artifacts"], true);
        assert_eq!(policy("empty")["status"], "configured");
        assert_eq!(policy("empty")["cleanup"], false);
        assert_eq!(policy("empty")["exclude_artifacts"], true);
        assert_eq!(policy("b")["cleanup"], true);
        assert_eq!(policy("b")["exclude_artifacts"], false);
        // Backup settings are inherited from the nearest valid policy; cleanup never is.
        assert_eq!(policy("b/n")["status"], "unconfigured");
        assert_eq!(policy("b/n")["cleanup"], false);
        assert_eq!(policy("b/n")["exclude_artifacts"], false);
        assert!(policy("b/n")["inherited_from"].as_str().expect("parent").ends_with('b'));
        // A nested policy wins, with defaults for omitted fields.
        assert_eq!(policy("b/own")["exclude_artifacts"], true);
        assert_eq!(policy("bad")["status"], "invalid");
        assert_eq!(policy("bad")["cleanup"], false);
        assert_eq!(policy("bad")["exclude_artifacts"], false);
        assert!(policy("bad")["error"].as_str().expect("error").contains("malformed"));
        // An invalid parent is passed over, so its nested project uses the defaults.
        assert_eq!(policy("bad/n")["exclude_artifacts"], true);
        assert_eq!(report["totals"]["configured"], 3);
        assert_eq!(report["totals"]["unconfigured"], 3);
        assert_eq!(report["totals"]["invalid_policies"], 1);
        assert_eq!(report["issues"][0]["category"], "policy");
        assert!(report["issues"][0]["path"].as_str().expect("path").ends_with(".clearcode"));

        let text = stdout(&fixture.run(&["projects"]));
        assert!(text.contains("policy: INVALID"), "{text}");
        assert!(text.contains("invalid policies: 1"), "{text}");
    }

    #[test]
    fn malformed_policies_are_rejected() {
        let fixture = Fixture::new(&["p/Cargo.toml", "p/target/CACHEDIR.TAG"]);
        for text in [
            "cleanup = \"true\"",
            "cleanup = 1",
            "exclude_artifacts = \"no\"",
            "cleanup = true\nunknown = true",
            "[cleanup]",
            "cleanup = true\ncleanup = true",
            "cleanup = tru",
        ] {
            fixture.policy(&["p"], text);
            let report = fixture.json(&["scan"], 2);
            let artifact = &report["candidates"][0];
            assert_eq!(artifact["cleanup"]["reason"], "invalid-policy", "{text}");
            assert_eq!(artifact["backup_exclusion"]["reason"], "invalid-policy", "{text}");
            assert_eq!(report["totals"]["cleanup_eligible"], 0, "{text}");
        }
    }

    #[test]
    fn scans_report_cleanup_and_backup_decisions_separately() {
        let fixture = Fixture::new(&[
            "rs/Cargo.toml",
            "rs/target/CACHEDIR.TAG",
            "net/a.csproj",
            "net/obj/project.assets.json",
            "net/bin/Debug/net8.0/a.dll",
        ]);
        fixture.policy(&["rs"], "cleanup = true\nexclude_artifacts = false\n");
        let report = fixture.scan(&[]);
        let artifacts = report["candidates"].as_array().expect("array");
        assert_eq!(fixture.relative(&report, "candidates"), ["net/bin", "net/obj", "rs/target"]);
        for net in &artifacts[..2] {
            assert_eq!(net["cleanup"]["permitted"], false);
            assert_eq!(net["cleanup"]["reason"], "unconfigured");
            assert_eq!(net["backup_exclusion"]["permitted"], true);
        }
        assert_eq!(artifacts[2]["cleanup"]["permitted"], true);
        assert_eq!(artifacts[2]["backup_exclusion"]["reason"], "disabled");
        let totals = &report["totals"];
        assert_eq!(totals["candidates"], 3);
        assert_eq!(totals["candidate_bytes"], 3);
        assert_eq!(totals["cleanup_eligible"], 1);
        assert_eq!(totals["cleanup_eligible_bytes"], 1);
        assert_eq!(totals["backup_excludable"], 2);
        assert_eq!(totals["backup_excludable_bytes"], 2);
        let text = stdout(&fixture.run(&["scan"]));
        for expected in ["Detected artifacts:", "Cleanup eligible:", "Backup excludable:"] {
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn plans_hold_only_permitted_artifacts() {
        let fixture = Fixture::new(MIXED);
        // Nothing is permitted yet: an empty plan is a valid result.
        let output = fixture.run(&["clean"]);
        assert_eq!(output.status.code(), Some(0));
        assert!(stdout(&output).contains("[retained: no project policy]"), "{}", stdout(&output));
        assert!(stderr(&output).contains("clearcode setup"), "{}", stderr(&output));
        let plan = fixture.save_plan(&[]);
        let saved: Value = serde_json::from_slice(&fs::read(&plan).expect("plan")).expect("JSON");
        assert_eq!(saved["candidates"], Value::Array(Vec::new()));

        for (web, expected) in [
            ("", &[][..]),
            ("cleanup = false", &[]),
            ("exclude_artifacts = true", &[]),
            ("cleanup = true", &["web/node_modules"]),
        ] {
            fixture.policy(&["web"], web);
            let plan = fixture.save_plan(&[]);
            let saved: Value =
                serde_json::from_slice(&fs::read(&plan).expect("plan")).expect("JSON");
            assert_eq!(fixture.relative(&saved, "candidates"), expected, "{web}");
        }
        let text = clean(&fixture, &["--verbose"], 0);
        assert!(text.contains("Selected: 1 directories"), "{text}");
        assert!(text.contains("Retained: 1 directories"), "{text}");
        assert!(text.contains("has no .clearcode file with cleanup = true"), "{text}");
    }

    #[test]
    fn cleanup_is_decided_by_the_owning_project_alone() {
        let fixture = Fixture::new(&[
            "p/Cargo.toml",
            "p/target/CACHEDIR.TAG",
            "p/sub/Cargo.toml",
            "p/sub/target/CACHEDIR.TAG",
            "p/py/pyproject.toml",
            "p/py/web/package.json",
            "p/py/web/__pycache__/a.pyc",
            "q/Cargo.toml",
            "q/target/CACHEDIR.TAG",
            "q/sub/Cargo.toml",
            "q/sub/target/CACHEDIR.TAG",
        ]);
        fixture.permit(&["p", "p/py", "q/sub"]);
        fixture.policy(&["q"], "cleanup = false\n");
        let report = fixture.scan(&[]);
        let artifacts = report["candidates"].as_array().expect("array");
        let decision = |relative: &str| {
            let index = fixture
                .relative(&report, "candidates")
                .iter()
                .position(|path| path == relative)
                .expect("artifact");
            artifacts[index]["cleanup"].clone()
        };
        assert_eq!(decision("p/target")["permitted"], true);
        // Permission is never inherited from a parent.
        assert_eq!(decision("p/sub/target")["reason"], "unconfigured");
        // Owned by `p/py`, whose permission suffices although it lies in an unconfigured project.
        assert_eq!(decision("p/py/web/__pycache__")["permitted"], true);
        // A nested project's own permission does not depend on its parent.
        assert_eq!(decision("q/target")["reason"], "disabled");
        assert_eq!(decision("q/sub/target")["permitted"], true);
    }

    #[test]
    fn a_policy_inside_an_artifact_protects_it() {
        let fixture = Fixture::new(&["p/Cargo.toml", "p/target/CACHEDIR.TAG", "p/target/x/y"]);
        fixture.permit(&["p"]);
        fixture.policy(&["p/target/x"], "cleanup = false");
        let report = fixture.scan(&[]);
        assert_eq!(report["totals"]["candidates"], 0);
        let skipped = report["skipped"].as_array().expect("array");
        assert!(skipped.iter().any(|note| {
            note["category"] == "protected"
                && note["message"].as_str().is_some_and(|m| m.contains("policy file"))
        }));
        // Neither removed nor excluded from backups.
        assert_eq!(stdout(&fixture.run(&["exclusions"])), "");
    }

    #[test]
    fn policies_outside_project_roots_are_ignored() {
        let fixture =
            Fixture::new(&["folder/x", "folder/p/Cargo.toml", "folder/p/target/CACHEDIR.TAG"]);
        fixture.permit(&["folder"]);
        let report = fixture.scan(&[]);
        assert_eq!(report["candidates"][0]["cleanup"]["reason"], "unconfigured");
        let categories: Vec<_> =
            report["skipped"].as_array().expect("array").iter().map(|n| &n["category"]).collect();
        assert_eq!(categories, ["policy"]);
    }

    #[cfg(windows)]
    #[test]
    fn the_name_must_match_exactly() {
        let fixture = Fixture::new(&["p/Cargo.toml", "p/target/CACHEDIR.TAG"]);
        fixture.write("p/.CLEARCODE", "cleanup = true");
        let report = fixture.json(&["scan"], 2);
        assert_eq!(report["candidates"][0]["cleanup"]["reason"], "invalid-policy");
        let message = report["issues"][0]["message"].as_str().expect("message");
        assert!(message.contains("named exactly"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn linked_policies_grant_nothing() {
        let fixture = Fixture::new(&["p/Cargo.toml", "p/target/CACHEDIR.TAG"]);
        let elsewhere = fixture.outside().join("permitting");
        fs::write(&elsewhere, "cleanup = true").expect("file");
        std::os::unix::fs::symlink(&elsewhere, fixture.root().join("p/.clearcode")).expect("link");
        let report = fixture.json(&["scan"], 2);
        assert_eq!(report["candidates"][0]["cleanup"]["reason"], "invalid-policy");
    }
}

mod exclusions {
    use super::*;

    const PROJECTS: &[&str] =
        &["a b/Cargo.toml", "a b/target/CACHEDIR.TAG", "ñ/package.json", "ñ/node_modules/x/y"];

    fn export(fixture: &Fixture, args: &[&str]) -> String {
        let output = fixture.run(&[&["exclusions"], args].concat());
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        stdout(&output)
    }

    #[test]
    fn lists_are_rooted_at_the_scan_root_with_forward_slashes() {
        let fixture = Fixture::new(PROJECTS);
        let before = fixture.snapshot();
        assert_eq!(export(&fixture, &[]), "/a b/target/**\n/ñ/node_modules/**\n");
        assert_eq!(export(&fixture, &["--language", "rust"]), "/a b/target/**\n");
        // Relative to whatever root is scanned.
        assert_eq!(export(&fixture, &["a b"]), "/target/**\n");
        assert_eq!(fixture.snapshot(), before);
        // Only the Rclone format exists.
        let output = fixture.run(&["exclusions", "--format", "paths"]);
        assert_eq!(output.status.code(), Some(2));
    }

    #[test]
    fn backup_policies_are_independent_of_cleanup() {
        let fixture = Fixture::new(&[
            "rs/Cargo.toml",
            "rs/target/CACHEDIR.TAG",
            "net/a.csproj",
            "net/obj/project.assets.json",
            "net/bin/Debug/net8.0/a.dll",
            "src/bin/tool.sh",
            "src/obj/notes",
        ]);
        fixture.policy(&["rs"], "cleanup = true\nexclude_artifacts = false\n");
        // Reproducible .NET output is excluded although it may not be removed, and the Rust
        // target is kept in backups although it may be removed.
        assert_eq!(export(&fixture, &[]), "/net/bin/**\n/net/obj/**\n");
        let plan = fixture.save_plan(&[]);
        let saved: Value = serde_json::from_slice(&fs::read(&plan).expect("plan")).expect("JSON");
        assert_eq!(fixture.relative(&saved, "candidates"), ["rs/target"]);
        // Exclusion can be switched off per project, and an empty policy restores the default.
        fixture.policy(&["net"], "exclude_artifacts = false\n");
        assert_eq!(export(&fixture, &[]), "");
        fixture.policy(&["net"], "");
        assert_eq!(export(&fixture, &[]).lines().count(), 2);
    }

    /// Names with pattern characters, beside similarly named directories that must stay in.
    const SIMILAR: &[&str] = &[
        "app [1]/package.json",
        "app [1]/node_modules/m/x",
        "app 1/package.json",
        "app 1/node_modules-old/x",
        "{curly}/Cargo.toml",
        "{curly}/target/CACHEDIR.TAG",
        "{curly}/target2/x",
        "{curly}/src/target/x",
        "c/Cargo.toml",
        "c/target/CACHEDIR.TAG",
        "cc/Cargo.toml",
        "cc/src/x",
        "x.y+(z)^$!#;/package.json",
        "x.y+(z)^$!#;/node_modules/x",
        "über/package.json",
        "über/node_modules/x",
    ];

    #[test]
    fn patterns_match_only_the_detected_literal_paths() {
        let fixture = Fixture::new(SIMILAR);
        let list = export(&fixture, &[]);
        // Sorted by bytes, so the escaped brace comes first.
        assert_eq!(
            list,
            "/\\{curly\\}/target/**\n/app \\[1\\]/node_modules/**\n/c/target/**\n\
             /x.y+(z)^$!#;/node_modules/**\n/über/node_modules/**\n"
        );
        let excluded = [
            "{curly}/target/",
            "app [1]/node_modules/",
            "c/target/",
            "x.y+(z)^$!#;/node_modules/",
            "über/node_modules/",
        ];
        assert_rclone_skips_only(&fixture, &list, &excluded);
    }

    /// Rclone itself, if installed, lists exactly the files outside the excluded directories.
    fn assert_rclone_skips_only(fixture: &Fixture, list: &str, excluded: &[&str]) {
        let file = fixture.outside().join("exclusions.txt");
        fs::write(&file, list).expect("list");
        let Ok(output) = std::process::Command::new("rclone")
            .args(["lsf", "-R", "--files-only", "--exclude-from"])
            .arg(&file)
            .arg(fixture.root())
            .output()
        else {
            // The isolated test environments install Rclone and require this check.
            assert!(
                std::env::var_os("CLEARCODE_REQUIRE_RCLONE").is_none(),
                "rclone is required but could not be started"
            );
            eprintln!("skipped: rclone is not installed");
            return;
        };
        assert!(output.status.success(), "{}", stderr(&output));
        let mut listed: Vec<_> = stdout(&output).lines().map(str::to_owned).collect();
        listed.sort();
        let mut expected: Vec<_> = fixture
            .files()
            .into_iter()
            .filter(|file| !excluded.iter().any(|dir| file.starts_with(dir)))
            .collect();
        expected.sort();
        assert_eq!(listed, expected);
    }

    /// The layouts that a real backup included although exclusions were applied.
    const REGENERABLE: &[&str] = &[
        "godg/frontend/package.json",
        "godg/frontend/svelte.config.js",
        "godg/frontend/src/routes/+page.svelte",
        "godg/frontend/.svelte-kit/ambient.d.ts",
        "godg/frontend/.svelte-kit/generated/client/app.js",
        "godg/frontend/.svelte-kit/output/client/_app/version.json",
        "godg/frontend/.svelte-kit/output/server/index.js",
        // Out-of-source build of a library whose sources were moved into `src` later.
        "glfw-3.3.7/src/CMakeLists.txt",
        "glfw-3.3.7/src/src/CMakeLists.txt",
        "glfw-3.3.7/build/CMakeCache.txt",
        "glfw-3.3.7/build/CMakeFiles/3.22.2/CMakeSystem.cmake",
        "glfw-3.3.7/build/GLFW.sln",
        "glfw-3.3.7/build/ALL_BUILD.vcxproj",
        "glfw-3.3.7/build/examples/splitview.dir/Debug/vc143.pdb",
        "glfw-3.3.7/glfw-3.3.7.bin.WIN64/lib-vc2022/glfw3.lib",
        "cpp/vcpkg/.vcpkg-root",
        "cpp/vcpkg/ports/glfw3/vcpkg.json",
        "cpp/vcpkg/ports/glfw3/portfile.cmake",
        "cpp/vcpkg/installed/vcpkg/status",
        "cpp/vcpkg/downloads/cmake-3.22.2-windows-i386.zip",
        "cpp/vcpkg/downloads/tools/cmake-3.22.2-windows/share/Modules/CMakeLists.txt",
        "cpp/vcpkg/buildtrees/glfw3/config-x64-windows-out.log",
        "cpp/vcpkg/buildtrees/glfw3/x64-windows-dbg/CMakeCache.txt",
        "cpp/vcpkg/buildtrees/glfw3/x64-windows-dbg/CMakeFiles/x",
        "cpp/vcpkg/packages/glfw3_x64-windows/BUILD_INFO",
        "cpp/vcpkg/helloworld/CMakeLists.txt",
        "cpp/vcpkg/helloworld/main.cpp",
        "emsdk/emsdk_manifest.json",
        "emsdk/emsdk.py",
        "emsdk/upstream/.emsdk_version",
        "emsdk/upstream/emscripten/package.json",
        "emsdk/upstream/emscripten/node_modules/acorn/package.json",
        "emsdk/upstream/bin/clang.exe",
        "emsdk/node/22.16.0_64bit/.emsdk_version",
        "emsdk/node/22.16.0_64bit/bin/node.exe",
        "emsdk/downloads/node-v22.16.0-win-x64.zip",
        "emsdk/example/CMakeLists.txt",
        "emsdk/example/main.cpp",
        "emsdk/scripts/update.py",
    ];

    #[test]
    fn sdk_caches_and_build_output_are_excluded_but_sources_are_not() {
        let fixture = Fixture::new(REGENERABLE);
        let list = export(&fixture, &[]);
        let excluded = [
            "cpp/vcpkg/buildtrees/",
            "cpp/vcpkg/downloads/",
            "cpp/vcpkg/packages/",
            "emsdk/downloads/",
            "emsdk/node/22.16.0_64bit/",
            "emsdk/upstream/",
            "glfw-3.3.7/build/",
            "godg/frontend/.svelte-kit/",
        ];
        let lines: Vec<_> = excluded.iter().map(|dir| format!("/{dir}**\n")).collect();
        assert_eq!(list, lines.concat());
        assert_rclone_skips_only(&fixture, &list, &excluded);

        // Explicit keep rules still win: a project policy and a configured exclusion.
        fixture.policy(&["glfw-3.3.7", "cpp/vcpkg"], "exclude_artifacts = false\n");
        let list = export(&fixture, &["--exclude", "emsdk/upstream"]);
        assert_eq!(
            list,
            "/emsdk/downloads/**\n/emsdk/node/22.16.0_64bit/**\n/godg/frontend/.svelte-kit/**\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unrepresentable_paths_are_reported_and_kept_in_backups() {
        let fixture = Fixture::new(&["ok/package.json", "ok/node_modules/x"]);
        fixture.write("a\nb/package.json", "{}");
        fixture.write("a\nb/node_modules/x", "x");
        fixture.write("back\\slash/package.json", "{}");
        fixture.write("back\\slash/node_modules/x", "x");
        let output = fixture.run(&["exclusions"]);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(stdout(&output), "/back\\\\slash/node_modules/**\n/ok/node_modules/**\n");
        assert!(stderr(&output).contains("control character"), "{}", stderr(&output));
    }

    #[test]
    fn empty_selections_are_empty() {
        let fixture = Fixture::new(&["x"]);
        assert_eq!(export(&fixture, &[]), "");
    }

    #[test]
    fn incomplete_lists_are_still_written_but_fail() {
        let fixture = Fixture::new(PROJECTS);
        let file = fixture.outside().join("out.txt");
        let name = file.to_str().expect("UTF-8");
        fs::write(&file, "old").expect("file");
        assert_eq!(export(&fixture, &["--output", name]), "");
        assert_eq!(
            fs::read_to_string(&file).expect("list"),
            "/a b/target/**\n/ñ/node_modules/**\n"
        );

        let locked = fixture.root().join("ñ").join("node_modules").join("x");
        if deny_listing(&locked) {
            let to_file = fixture.run(&["exclusions", "--output", name]);
            let to_stdout = fixture.run(&["exclusions"]);
            allow_listing(&locked);
            for output in [&to_file, &to_stdout] {
                assert_eq!(output.status.code(), Some(2));
                assert!(stderr(output).contains("incomplete"), "{}", stderr(output));
            }
            // The unreadable artifact stays in backups; nothing stale is left in place.
            assert_eq!(stdout(&to_stdout), "/a b/target/**\n");
            assert_eq!(fs::read_to_string(&file).expect("list"), "/a b/target/**\n");
        }
        allow_listing(&locked);
        let broken = Fixture::new(&["p/Cargo.toml", "p/target/CACHEDIR.TAG"]);
        broken.policy(&["p"], "exclude_artifacts = maybe");
        let output = broken.run(&["exclusions"]);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(stdout(&output), "");

        let missing = fixture.outside().join("missing").join("x");
        let output = fixture.run(&["exclusions", "--output", missing.to_str().expect("UTF-8")]);
        assert_eq!(output.status.code(), Some(1));
        let leftovers = fs::read_dir(fixture.outside()).expect("directory").count();
        assert_eq!(leftovers, 1, "temporary files were left behind");
    }
}
