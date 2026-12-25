//! Backup exclusions in Rclone filter syntax.
//!
//! Each excluded artifact becomes one line `/<path relative to the scan root>/**`, which Rclone
//! anchors at the root of the transfer. The source given to Rclone must therefore be the scan root.
//! Names are escaped so that each line matches exactly one literal directory. A name that Rclone
//! would see differently is reported instead of being approximated by a broader pattern.
//!
//! See <https://rclone.org/filtering/>.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

/// Characters with a meaning in Rclone glob patterns; a backslash makes them literal. Rclone
/// rejects an unmatched `]` as well, although its documentation does not list it as reserved.
const RESERVED: &[char] = &['\\', '*', '?', '[', ']', '{', '}'];

/// Rclone's local backend translates these to and from characters that some filesystems forbid,
/// so a name containing them is not seen by Rclone as it is stored.
fn is_translated(c: char) -> bool {
    matches!(c, '\u{2400}'..='\u{2421}' | '\u{201B}')
        || matches!(
            c,
            '\u{FF02}'
                | '\u{FF0A}'
                | '\u{FF0E}'
                | '\u{FF0F}'
                | '\u{FF1A}'
                | '\u{FF1C}'
                | '\u{FF1E}'
                | '\u{FF1F}'
                | '\u{FF3C}'
                | '\u{FF5C}'
        )
}

/// An exclusion list and the directories that could not be expressed in it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RcloneList {
    /// Sorted, unique lines, each ending with a line feed.
    pub text: String,
    pub lines: usize,
    /// Directories left out of the list, with the reason. They stay in backups.
    pub unrepresentable: Vec<(PathBuf, String)>,
}

/// Builds the exclusion list for directories below `root`.
pub fn rclone<'a>(root: &Path, directories: impl IntoIterator<Item = &'a Path>) -> RcloneList {
    let mut list = RcloneList::default();
    let mut lines = BTreeSet::new();
    for directory in directories {
        match pattern(root, directory) {
            Ok(line) => {
                lines.insert(line);
            }
            Err(reason) => list.unrepresentable.push((directory.to_path_buf(), reason)),
        }
    }
    list.lines = lines.len();
    for line in lines {
        list.text.push_str(&line);
        list.text.push('\n');
    }
    list
}

/// The pattern matching `directory` and everything below it, relative to `root`.
fn pattern(root: &Path, directory: &Path) -> Result<String, String> {
    let relative =
        directory.strip_prefix(root).map_err(|_| "is outside the scan root".to_owned())?;
    let mut pattern = String::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err("is not a plain path below the scan root".into());
        };
        let name = name.to_str().ok_or("has a name that is not valid UTF-8")?;
        check_name(name)?;
        pattern.push('/');
        for c in name.chars() {
            if RESERVED.contains(&c) {
                pattern.push('\\');
            }
            pattern.push(c);
        }
    }
    if pattern.is_empty() {
        return Err("is the scan root itself".into());
    }
    pattern.push_str("/**");
    Ok(pattern)
}

fn check_name(name: &str) -> Result<(), String> {
    if name.chars().any(char::is_control) {
        return Err("has a name with a control character, which a line cannot hold".into());
    }
    if name.chars().any(is_translated) {
        return Err("has a name with a character that Rclone translates".into());
    }
    // Rclone stores such names on Windows in an encoded form.
    if cfg!(windows) && name.ends_with([' ', '.']) {
        return Err("has a name ending in a space or period".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(root: &Path, relative: &[&str]) -> RcloneList {
        let paths: Vec<PathBuf> = relative
            .iter()
            .map(|path| path.split('/').fold(root.to_path_buf(), |path, part| path.join(part)))
            .collect();
        rclone(root, paths.iter().map(PathBuf::as_path))
    }

    #[test]
    fn lines_are_rooted_sorted_and_unique() {
        let root = Path::new(if cfg!(windows) { r"D:\Data\Projects" } else { "/data/projects" });
        let result = list(
            root,
            &[
                "source/repos/Example/obj",
                "Development/blentinel/target",
                "source/repos/Example/bin",
                "Development/m4b/target",
                "Development/m4b/target",
            ],
        );
        assert_eq!(
            result.text,
            "/Development/blentinel/target/**\n/Development/m4b/target/**\n\
             /source/repos/Example/bin/**\n/source/repos/Example/obj/**\n"
        );
        assert_eq!(result.lines, 4);
        assert!(result.unrepresentable.is_empty());
        assert_eq!(list(root, &[]), RcloneList::default());
    }

    #[test]
    fn metacharacters_are_literal_and_spaces_and_unicode_are_kept() {
        let root = Path::new("root");
        let result = list(root, &["my app ñ/{a}[b]*?/node_modules", "x.y+(z)^$!#;/target"]);
        assert_eq!(
            result.text,
            "/my app ñ/\\{a\\}\\[b\\]\\*\\?/node_modules/**\n/x.y+(z)^$!#;/target/**\n"
        );
        #[cfg(unix)]
        assert_eq!(list(root, &["a\\b/target"]).text, "/a\\\\b/target/**\n");
    }

    #[test]
    fn unrepresentable_names_are_reported() {
        let root = Path::new("root");
        for name in ["a\nb", "a\rb", "tab\there", "full\u{FF0A}width", "quote\u{201B}d", "\u{2400}"]
        {
            let result = list(root, &[&format!("{name}/target")]);
            assert_eq!(result.text, "", "{name:?}");
            assert_eq!(result.unrepresentable.len(), 1, "{name:?}");
        }
        assert_eq!(rclone(root, [root]).unrepresentable.len(), 1);
        assert_eq!(rclone(root, [Path::new("other/target")]).unrepresentable.len(), 1);
    }
}
