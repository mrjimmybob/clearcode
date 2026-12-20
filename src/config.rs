//! TOML configuration loading and validation.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use glob::Pattern;
use serde::Deserialize;

use crate::technology::Technology;

/// Validated configuration. The default value means "built-in rules only".
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub scan: ScanConfig,
    pub rules: RulesConfig,
    pub safety: SafetyConfig,
    pub custom_rules: Vec<CustomRule>,
}

/// The `[scan]` table.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanConfig {
    pub exclude: Vec<PathBuf>,
    pub jobs: Option<NonZeroUsize>,
}

/// The `[safety]` table.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SafetyConfig {
    /// Absolute directories below which cleanup may be applied. Empty disables cleanup.
    pub allowed_roots: Vec<PathBuf>,
}

/// The `[rules]` table.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RulesConfig {
    pub disabled: Vec<Technology>,
}

/// A user-defined project-local artifact rule.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomRule {
    pub id: String,
    pub language: Technology,
    /// File names or globs matched in the project root; any match activates the rule.
    pub markers: Vec<String>,
    /// Literal project-relative directories.
    pub directories: Vec<String>,
    /// Entries that must all exist inside a candidate.
    #[serde(default)]
    pub required_entries: Vec<String>,
}

impl Config {
    /// Loads the explicit file, otherwise the user's configuration file, otherwise defaults.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit {
            let text = fs::read_to_string(path)
                .with_context(|| format!("cannot read configuration '{}'", path.display()))?;
            return Self::parse_file(&text, path);
        }
        let Some(path) = user_config_path() else {
            return Ok(Self::default());
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse_file(&text, &path),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error)
                .with_context(|| format!("cannot read configuration '{}'", path.display())),
        }
    }

    fn parse_file(text: &str, path: &Path) -> Result<Self> {
        Self::parse(text).with_context(|| format!("invalid configuration '{}'", path.display()))
    }

    /// Parses and validates configuration text.
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text.trim_start_matches('\u{feff}'))?;
        for root in &config.safety.allowed_roots {
            let has_parent = root.components().any(|c| matches!(c, Component::ParentDir));
            if !root.is_absolute() || has_parent {
                bail!("allowed root '{}' must be an absolute path without '..'", root.display());
            }
        }
        let mut ids = HashSet::new();
        for rule in &config.custom_rules {
            if !ids.insert(rule.id.as_str()) {
                bail!("duplicate custom rule id '{}'", rule.id);
            }
            rule.validate().with_context(|| format!("custom rule '{}'", rule.id))?;
        }
        Ok(config)
    }
}

impl CustomRule {
    fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            bail!("id must not be empty");
        }
        if self.markers.is_empty() || self.directories.is_empty() {
            bail!("markers and directories must each contain at least one value");
        }
        for marker in &self.markers {
            if marker.is_empty() || marker.contains(['/', '\\']) {
                bail!("marker '{marker}' must be a file name or glob in the project root");
            }
            Pattern::new(marker).with_context(|| format!("invalid marker glob '{marker}'"))?;
        }
        for path in self.directories.iter().chain(&self.required_entries) {
            validate_relative(path)?;
        }
        Ok(())
    }
}

/// Accepts only non-empty relative paths made of ordinary components outside Git metadata.
fn validate_relative(text: &str) -> Result<()> {
    let path = Path::new(text);
    // Backslashes separate components on Windows only; reject rooted forms on every platform.
    if text.is_empty() || text.starts_with(['/', '\\']) {
        bail!("'{text}' must be a relative path");
    }
    for component in path.components() {
        match component {
            Component::Normal(name) if crate::fs_safety::is_git_metadata(name) => {
                bail!("'{text}' must not refer to Git metadata")
            }
            Component::Normal(_) => {}
            _ => bail!("'{text}' must be relative and must not contain '.' or '..' components"),
        }
    }
    Ok(())
}

fn user_config_path() -> Option<PathBuf> {
    let absolute = |name: &str| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        absolute("APPDATA")?
    } else {
        absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))?
    };
    Some(base.join("clearcode").join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "[[custom_rules]]\nid='a'\nlanguage='go'\nmarkers=['go.mod']\n";

    #[test]
    fn specification_example_is_valid() -> Result<()> {
        let config = Config::parse(
            r#"
            [scan]
            exclude = ["vendor-experiments", "archives"]
            jobs = 8
            [rules]
            disabled = ["python", "gradle"]
            [[custom_rules]]
            id = "internal-cmake-output"
            language = "cpp"
            markers = ["CMakeLists.txt"]
            directories = ["build-custom"]
            required_entries = ["CMakeCache.txt", "CMakeFiles"]
            "#,
        )?;
        assert_eq!(config.scan.jobs.map(NonZeroUsize::get), Some(8));
        assert_eq!(config.rules.disabled, [Technology::Python, Technology::Gradle]);
        assert_eq!(config.custom_rules.len(), 1);
        Ok(())
    }

    #[test]
    fn invalid_values_are_rejected() {
        for text in [
            "unknown = 1",
            "[scan]\njobs = 0",
            "[rules]\ndisabled = ['cobol']",
            "[safety]\nallowed_roots = ['dev']",
            "[safety]\nallowed_roots = ['']",
            "[safety]\nallowed_roots = ['/work/../home']",
            "[safety]\nallowed_roots = ['C:/work/../Users']",
            "[safety]\nallow_everything = true",
            &format!("{RULE}directories=['../x']"),
            &format!("{RULE}directories=['/x']"),
            &format!("{RULE}directories=['.']"),
            &format!("{RULE}directories=['.git/x']"),
            &format!("{RULE}directories=[]"),
            &format!("{RULE}directories=['x']\n{RULE}directories=['y']"),
            "[[custom_rules]]\nid='a'\nlanguage='go'\nmarkers=['[']\ndirectories=['x']",
        ] {
            assert!(Config::parse(text).is_err(), "accepted: {text}");
        }
    }
}
