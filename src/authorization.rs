//! Decides where destructive operations may happen.
//!
//! Two independent checks apply. Protected locations, derived from the operating system at run
//! time, can never be cleaned. Everywhere else, cleanup needs a root that the user listed in the
//! configuration. Both fail closed: what cannot be determined is not permitted.

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::fs_safety::{
    Identity, display_path, is_filesystem_root, is_git_metadata, same_name, strip_verbatim,
};

/// Directory names that hold installed applications or their data, wherever they are. This also
/// covers Windows volumes that belong to another installation or are mounted on Linux.
const APPLICATION_DIRECTORIES: &[&str] =
    &["AppData", "Program Files", "Program Files (x86)", "ProgramData", "WindowsApps"];

/// Locations that are never cleaned, regardless of configuration.
#[derive(Debug, Default)]
pub struct ProtectedLocations {
    /// User home directories. These and their ancestors are protected, as are hidden directories
    /// directly inside them, where tools keep installations and state.
    homes: Vec<PathBuf>,
    /// Directories protected with everything below them, and everything above.
    trees: Vec<PathBuf>,
}

impl ProtectedLocations {
    /// Determines the protected locations of this system.
    ///
    /// # Errors
    ///
    /// Fails if no user home directory can be determined.
    pub fn detect() -> Result<Self> {
        let (mut homes, mut trees) = system_locations();
        // The environment can add locations but never replace those the system reports.
        homes.extend(["HOME", "USERPROFILE"].into_iter().filter_map(absolute_variable));
        const VARIABLES: &[&str] = &[
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ];
        trees.extend(VARIABLES.iter().copied().filter_map(absolute_variable));
        if homes.is_empty() {
            bail!("cannot determine the user home directories, so nothing can be cleaned safely");
        }
        Ok(Self { homes: normalize(homes), trees: normalize(trees) })
    }

    /// Explains why a resolved directory must not be cleaned, if it must not.
    pub fn reason(&self, path: &Path) -> Option<String> {
        let path = comparable(path);
        if path.parent().is_none() {
            return Some("is a filesystem or volume root".into());
        }
        let names: Vec<&str> = path
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect();
        if path.components().any(|component| is_git_metadata(component.as_os_str())) {
            return Some("is inside Git metadata".into());
        }
        let is_application =
            |name: &&&str| APPLICATION_DIRECTORIES.iter().any(|d| name.eq_ignore_ascii_case(d));
        if let Some(name) = names.iter().find(is_application) {
            return Some(format!("is inside an application directory ({name})"));
        }
        if path.components().any(|component| matches!(component, Component::ParentDir)) {
            return Some("contains a parent directory component".into());
        }
        if cfg!(windows) && names.first().is_some_and(|name| name.eq_ignore_ascii_case("Windows")) {
            return Some("is inside a Windows system directory".into());
        }
        if let Some(tree) = self.trees.iter().find(|tree| is_within(&path, tree)) {
            return Some(format!("is inside the protected directory {}", tree.display()));
        }
        if let Some(tree) = self.trees.iter().find(|tree| is_within(tree, &path)) {
            return Some(format!("contains the protected directory {}", tree.display()));
        }
        if let Some(home) = self.homes.iter().find(|home| is_within(home, &path)) {
            return Some(format!("is or contains the home directory {}", home.display()));
        }
        let hidden = self.homes.iter().find_map(|home| {
            let inside = path.components().nth(home.components().count())?;
            let name = inside.as_os_str().to_str()?;
            (is_within(&path, home) && name.starts_with('.')).then_some(name)
        });
        hidden.map(|name| format!("is inside application data in a home directory ({name})"))
    }
}

/// Permission to remove directories strictly below the configured roots.
#[derive(Debug)]
pub struct Authorizer {
    protected: ProtectedLocations,
    /// Resolved roots with the filesystem each one is on.
    roots: Vec<(PathBuf, Identity)>,
    mount_points: Vec<PathBuf>,
}

impl Authorizer {
    /// Resolves and validates every configured root.
    ///
    /// # Errors
    ///
    /// Fails if no root is configured, or if any root is missing or protected. One bad root
    /// disables all destructive operations.
    pub fn new(config: &Config, protected: ProtectedLocations) -> Result<Self> {
        if config.safety.allowed_roots.is_empty() {
            bail!(
                "destructive operations are disabled: the configuration has no \
                 [safety] allowed_roots"
            );
        }
        let mut roots = Vec::new();
        for configured in &config.safety.allowed_roots {
            let context = || format!("allowed root '{}'", configured.display());
            let root = fs::canonicalize(configured).with_context(context)?;
            if !root.is_dir() {
                bail!("{} is not a directory", context());
            }
            if is_filesystem_root(&root).with_context(context)? {
                bail!("{} is a filesystem or volume root", context());
            }
            // Check the configured spelling as well as what it resolves to.
            for path in [configured.as_path(), &root] {
                if let Some(reason) = protected.reason(path) {
                    bail!("{} {reason}", context());
                }
            }
            let identity = Identity::of(&root).with_context(context)?;
            roots.push((root, identity));
        }
        Ok(Self { protected, roots, mount_points: mount_points()? })
    }

    /// Checks a path by name only, so that a whole plan can be refused before anything happens.
    ///
    /// # Errors
    ///
    /// Returns the reason why the path may not be removed.
    pub fn check_path(&self, path: &Path) -> Result<(), String> {
        if let Some(reason) = self.protected.reason(path) {
            return Err(reason);
        }
        self.root_of(path).map(|_| ())
    }

    /// Checks the directory as it is on disk now: reached without links or aliases, on the same
    /// filesystem as its authorized root, and free of mounts.
    ///
    /// # Errors
    ///
    /// Returns the reason why the directory may not be removed.
    pub fn check_on_disk(&self, path: &Path) -> Result<(), String> {
        self.check_path(path)?;
        let resolved = fs::canonicalize(path).map_err(|error| error.to_string())?;
        if resolved != path {
            return Err("is reached through a link or path alias".into());
        }
        let (root, root_identity) = self.root_of(path)?;
        if Identity::of(root).ok() != Some(*root_identity) {
            return Err("authorized root was replaced".into());
        }
        let identity = Identity::of(path).map_err(|error| error.to_string())?;
        if !identity.is_same_volume(root_identity) {
            return Err("is on another filesystem than its authorized root".into());
        }
        // Bind mounts share the filesystem identity of their source, so look for them by name.
        let is_below_root = |mount: &&PathBuf| is_within(mount, root) && *mount != root;
        let affects = |mount: &&PathBuf| is_within(path, mount) || is_within(mount, path);
        match self.mount_points.iter().filter(is_below_root).find(affects) {
            Some(mount) => Err(format!("is affected by the mount point {}", mount.display())),
            None => Ok(()),
        }
    }

    fn root_of(&self, path: &Path) -> Result<&(PathBuf, Identity), String> {
        self.roots
            .iter()
            .find(|(root, _)| is_within(path, root) && !is_within(root, path))
            .ok_or_else(|| "is not strictly inside an allowed root".into())
    }
}

/// Component-aware containment, including equality, with the platform's case sensitivity.
fn is_within(path: &Path, base: &Path) -> bool {
    let (path, base) = (comparable(path), comparable(base));
    let mut components = path.components();
    base.components().all(|expected| {
        components.next().is_some_and(|actual| {
            actual == expected
                || match (actual.as_os_str().to_str(), expected.as_os_str().to_str()) {
                    (Some(actual), Some(expected)) => same_name(actual, expected),
                    _ => false,
                }
        })
    })
}

/// Removes the verbatim prefix, which canonical paths have and configured ones do not.
fn comparable(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(text) => PathBuf::from(strip_verbatim(text)),
        None => path.to_path_buf(),
    }
}

/// Resolves links, keeping the original spelling too in case it is compared before resolution.
fn normalize(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut result: Vec<PathBuf> = paths
        .into_iter()
        .flat_map(|path| [fs::canonicalize(&path).ok(), Some(path)])
        .flatten()
        .map(|path| comparable(&path))
        .collect();
    result.sort();
    result.dedup();
    result
}

fn absolute_variable(name: &str) -> Option<PathBuf> {
    env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute())
}

/// Immediate subdirectories, used to find every user's home directory.
fn subdirectories(path: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(path).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).filter(|path| path.is_dir()).collect()
}

/// Home directories and protected trees according to Windows itself.
#[cfg(windows)]
fn system_locations() -> (Vec<PathBuf>, Vec<PathBuf>) {
    use known_folders::{KnownFolder as K, get_known_folder_path};
    let mut homes: Vec<_> = get_known_folder_path(K::Profile).into_iter().collect();
    if let Some(users) = get_known_folder_path(K::UserProfiles) {
        homes.extend(subdirectories(&users));
    }
    let trees = [
        K::Windows,
        K::System,
        K::ProgramFiles,
        K::ProgramFilesX86,
        K::ProgramData,
        K::LocalAppData,
        K::LocalAppDataLow,
        K::RoamingAppData,
        K::UserProgramFiles,
    ];
    (homes, trees.into_iter().filter_map(get_known_folder_path).collect())
}

/// Home directories from the user database, and standard system directories.
#[cfg(unix)]
fn system_locations() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let users = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let mut homes: Vec<PathBuf> = users
        .lines()
        .filter_map(|line| line.split(':').nth(5))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect();
    homes.push("/root".into());
    homes.extend(subdirectories(Path::new("/home")));
    // Standard locations from the Filesystem Hierarchy Standard, not machine-specific ones.
    let trees = [
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/opt", "/proc", "/sbin",
        "/snap", "/sys", "/usr", "/var",
    ];
    (homes, trees.map(PathBuf::from).to_vec())
}

/// Current mount points. Windows mounts are reparse points, which resolving a path reveals.
#[cfg(target_os = "linux")]
fn mount_points() -> Result<Vec<PathBuf>> {
    let text = fs::read("/proc/self/mountinfo").context("cannot list mount points")?;
    Ok(parse_mount_points(&text))
}

#[cfg(not(target_os = "linux"))]
fn mount_points() -> Result<Vec<PathBuf>> {
    Ok(Vec::new())
}

/// Extracts the mount point field of `/proc/self/mountinfo`, where special characters are written
/// as three-digit octal escapes.
#[cfg(target_os = "linux")]
fn parse_mount_points(text: &[u8]) -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let unescape = |field: &[u8]| {
        let mut bytes = Vec::new();
        let mut rest = field;
        while let Some((&first, tail)) = rest.split_first() {
            let escaped = (first == b'\\')
                .then(|| tail.get(..3))
                .flatten()
                .and_then(|digits| std::str::from_utf8(digits).ok())
                .and_then(|digits| u8::from_str_radix(digits, 8).ok());
            bytes.push(escaped.unwrap_or(first));
            rest = if escaped.is_some() { &tail[3..] } else { tail };
        }
        PathBuf::from(OsString::from_vec(bytes))
    };
    text.split(|&byte| byte == b'\n')
        .filter_map(|line| line.split(|&byte| byte == b' ').nth(4))
        .map(unescape)
        .collect()
}

/// Describes a path and the reason it was refused.
pub fn refusal(path: &Path, reason: &str) -> String {
    let path = display_path(path).unwrap_or_else(|_| path.display().to_string());
    format!("{path} {reason}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turns `/a/b` into a path that is absolute on this platform.
    fn path(text: &str) -> PathBuf {
        if cfg!(windows) { format!("C:{}", text.replace('/', "\\")).into() } else { text.into() }
    }

    fn protected() -> ProtectedLocations {
        ProtectedLocations {
            homes: vec![path("/people/ana"), path("/people/luis")],
            trees: vec![path("/sys dir"), path("/people/ana/data")],
        }
    }

    #[test]
    fn protected_locations_are_refused() {
        for refused in [
            "/",
            "/people",
            "/people/ana",
            "/people/luis",
            "/people/ana/.vscode/extensions/x/node_modules",
            "/people/luis/.cargo",
            "/people/ana/data",
            "/people/ana/data/app/node_modules",
            "/people/ana/AppData/Local/Programs/x/node_modules",
            "/elsewhere/appdata/x",
            "/elsewhere/Program Files/app/node_modules",
            "/sys dir",
            "/sys dir/x/target",
            "/work/app/.git/hooks/target",
            "/work/app/../../people/ana/target",
        ] {
            assert!(protected().reason(&path(refused)).is_some(), "{refused}");
        }
        if cfg!(windows) {
            for refused in [r"c:\PEOPLE\Ana", r"\\?\C:\people\ana", r"D:\windows\x\target"] {
                assert!(protected().reason(Path::new(refused)).is_some(), "{refused}");
            }
        }
    }

    #[test]
    fn development_directories_are_not_protected() {
        for allowed in [
            "/work/app/target",
            "/people/ana/dev/app/node_modules",
            "/people/ana/dev/.hidden/target",
            "/people/anabel/target",
            "/people/ana/database/target",
            "/work/windows/target",
        ] {
            assert_eq!(protected().reason(&path(allowed)), None, "{allowed}");
        }
    }

    #[test]
    fn this_system_protects_its_own_locations() -> Result<()> {
        let protected = ProtectedLocations::detect()?;
        let home = env::home_dir().context("home directory")?;
        assert!(protected.reason(&home).is_some());
        assert!(protected.reason(home.parent().context("parent")?).is_some());
        assert!(protected.reason(&home.join(".cargo").join("x")).is_some());
        let system = if cfg!(windows) { r"C:\Windows\System32" } else { "/usr/lib" };
        assert!(protected.reason(Path::new(system)).is_some());
        Ok(())
    }

    #[test]
    fn missing_allowlist_disables_everything() {
        let error = Authorizer::new(&Config::default(), protected()).expect_err("refused");
        assert!(error.to_string().contains("disabled"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_points_are_unescaped() {
        let text = b"36 35 98:0 /m /mnt/my\\040disk rw - ext3 /dev/x rw\n1 2 0:1 / / rw - x x rw\n";
        assert_eq!(parse_mount_points(text), [Path::new("/mnt/my disk"), Path::new("/")]);
    }
}
