//! Temporary project trees shared by the integration tests.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

pub const MIXED: &[&str] = &[
    "app/Cargo.toml",
    "app/src/main.rs",
    "app/target/CACHEDIR.TAG",
    "app/target/debug/deps/lib",
    "web/package.json",
    "web/dist/index.html",
    "web/node_modules/.hidden/x",
    "web/node_modules/a/package.json",
    "tools/bin/run",
    "tools/empty/bin/",
];

/// Recognizes containers, Windows Sandbox, and VMs marked as disposable by a file that only an
/// administrator can create. Deliberately not controlled by environment variables.
pub fn is_disposable_environment() -> bool {
    let markers: &[&str] = if cfg!(windows) {
        &[r"C:\Users\WDAGUtilityAccount", r"C:\Windows\clearcode-disposable-vm"]
    } else {
        &["/run/.containerenv", "/.dockerenv", "/etc/clearcode-disposable-vm"]
    };
    markers.iter().any(|marker| Path::new(marker).exists())
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 output")
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A scan root plus an isolated user configuration directory.
pub struct Fixture {
    /// Removes the fixture when dropped.
    temp: TempDir,
    path: PathBuf,
}

impl Fixture {
    /// Creates the listed files for read-only tests. A trailing `/` creates an empty directory.
    pub fn new(paths: &[&str]) -> Self {
        // Not the system temporary directory, which is inside AppData on Windows.
        Self::below(Path::new(env!("CARGO_TARGET_TMPDIR")), paths)
    }

    /// Creates a fixture for destructive tests.
    ///
    /// Panics before creating anything unless this is a disposable environment whose setup named
    /// an absolute, existing directory for fixtures.
    pub fn isolated(paths: &[&str]) -> Self {
        assert!(is_disposable_environment(), "destructive tests must never run on a real machine");
        let base = env::var_os("CLEARCODE_FIXTURES").expect("CLEARCODE_FIXTURES is not set");
        let base = PathBuf::from(base);
        assert!(base.is_absolute() && base.is_dir(), "CLEARCODE_FIXTURES must be a directory");
        Self::below(&base, paths)
    }

    fn below(base: &Path, paths: &[&str]) -> Self {
        let temp = tempfile::tempdir_in(base).expect("temporary directory");
        // Like a user would see it: without links or a verbatim prefix.
        let path = fs::canonicalize(temp.path()).expect("temporary directory");
        let path = PathBuf::from(path.to_str().expect("UTF-8").trim_start_matches(r"\\?\"));
        assert!(path.is_absolute() && path.is_dir(), "invalid fixture directory");
        let fixture = Self { temp, path };
        fs::create_dir(fixture.root()).expect("root");
        fs::create_dir(fixture.outside()).expect("outside");
        for path in paths {
            fixture.write(path, "x");
        }
        fixture
    }

    /// Writes a configuration that allows only the given roots, and returns its path.
    pub fn safety_config(&self, roots: &[&Path]) -> PathBuf {
        let roots: Vec<_> = roots.iter().map(|root| format!("'{}'", root.display())).collect();
        let path = self.path.join("safety.toml");
        let text = format!("[safety]\nallowed_roots = [{}]\n", roots.join(", "));
        fs::write(&path, text).expect("configuration");
        path
    }

    /// Runs `clean --save-plan` and returns the path of the plan.
    pub fn save_plan(&self, args: &[&str]) -> PathBuf {
        let plan = self.outside().join("plan.json");
        let plan_text = plan.to_str().expect("UTF-8");
        let output = self.run(&[&["clean", "--save-plan", plan_text], args].concat());
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        plan
    }

    pub fn root(&self) -> PathBuf {
        self.path.join("my projects ñ")
    }

    /// A directory beside the scan root.
    pub fn outside(&self) -> PathBuf {
        self.path.join("outside root")
    }

    /// The only directory in PATH while clearcode runs.
    pub fn tools(&self) -> PathBuf {
        self.path.join("tools")
    }

    /// Sorted root-relative paths of all files, without following links.
    pub fn files(&self) -> Vec<String> {
        let root = self.root();
        let mut files: Vec<_> = self
            .snapshot()
            .into_iter()
            .filter(|(path, _)| path.symlink_metadata().is_ok_and(|m| m.is_file()))
            .filter_map(|(path, _)| Some(path.strip_prefix(&root).ok()?.to_str()?.to_owned()))
            .map(|path| path.replace('\\', "/"))
            .collect();
        files.sort();
        files
    }

    pub fn write(&self, path: &str, content: &str) {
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

    /// Writes a `.clearcode` policy into each root-relative project directory ("" is the root).
    pub fn policy(&self, projects: &[&str], content: &str) {
        for project in projects {
            let path = if project.is_empty() {
                ".clearcode".to_owned()
            } else {
                format!("{project}/.clearcode")
            };
            self.write(&path, content);
        }
    }

    /// Permits cleanup of the given projects, as `clearcode setup --clean` would.
    pub fn permit(&self, projects: &[&str]) {
        self.policy(projects, "cleanup = true\nexclude_artifacts = true\n");
    }

    pub fn user_config(&self, content: &str) {
        let directory = self.path.join("config").join("clearcode");
        fs::create_dir_all(&directory).expect("directory");
        fs::write(directory.join("config.toml"), content).expect("configuration");
    }

    /// Prepares the production executable with an isolated user configuration.
    ///
    /// Commands that remove files or replace policy files run only in a disposable environment.
    pub fn command(&self, args: &[&str]) -> Command {
        let is_writing = ["apply", "--apply", "setup"].iter().any(|word| args.contains(word));
        assert!(!is_writing || is_disposable_environment(), "refusing to run {args:?} here");
        let config = self.path.join("config");
        // The sandbox script runs prebuilt files from another location.
        let program =
            env::var_os("CLEARCODE_EXE").unwrap_or_else(|| env!("CARGO_BIN_EXE_clearcode").into());
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(self.root())
            .env("APPDATA", &config)
            .env("XDG_CONFIG_HOME", &config)
            .env("PATH", self.tools());
        command
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("clearcode runs")
    }

    pub fn json(&self, args: &[&str], code: i32) -> Value {
        let output = self.run(&[args, &["--format", "json"]].concat());
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{errors}");
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }

    pub fn scan(&self, args: &[&str]) -> Value {
        self.json(&[&["scan"], args].concat(), 0)
    }

    /// Converts reported absolute paths to root-relative ones with forward slashes.
    pub fn relative(&self, report: &Value, list: &str) -> Vec<String> {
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

    pub fn candidates(&self, args: &[&str]) -> Vec<String> {
        self.relative(&self.scan(args), "candidates")
    }

    pub fn snapshot(&self) -> Vec<(PathBuf, u64)> {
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
        visit(&self.path, &mut found);
        found.sort();
        found
    }
}

/// Creates a directory link: a junction on Windows, which needs no privileges.
pub fn link_directory(target: &Path, link: &Path) {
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

/// Denies listing a directory. Returns false if this user bypasses permissions, such as root.
pub fn deny_listing(path: &Path) -> bool {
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

pub fn allow_listing(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("permissions");
    }
    #[cfg(windows)]
    Command::new("icacls").arg(path).args(["/remove:d", "*S-1-1-0"]).output().expect("icacls");
}
