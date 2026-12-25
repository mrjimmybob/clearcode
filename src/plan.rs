//! Saved cleanup plans.
//!
//! A plan is the only input of destructive cleanup. It lists exact directories found by an earlier
//! scan; applying it never looks for more. Plans are plain JSON that anyone can edit, so a loaded
//! plan is treated as untrusted and grants no permission by itself. It holds only candidates that
//! project policies permitted when it was made; those policies are read again before removal.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::discovery::{Candidate, Category, Expected};
use crate::fs_safety::{Identity, display_path, write_atomically};
use crate::scan::ScanResult;
use crate::technology::Technology;

const KIND: &str = "clearcode-cleanup-plan";
const SCHEMA_VERSION: u32 = 1;

/// Serialized form of a cleanup plan.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupPlan {
    pub kind: String,
    pub schema_version: u32,
    /// RFC 3339 time in UTC.
    pub generated_at: String,
    /// Absolute scan root. Candidates are verified by walking down from here.
    pub root: String,
    /// Whether the scan could read everything in scope.
    pub complete: bool,
    /// Absolute paths excluded from the scan, which stay excluded when the plan is applied.
    pub exclusions: Vec<String>,
    pub candidates: Vec<PlannedCandidate>,
}

/// One directory to remove.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedCandidate {
    pub path: String,
    pub project: String,
    pub technology: Technology,
    pub artifact: String,
    /// Detection evidence, for review. It is gathered again before removal.
    pub reasons: Vec<String>,
    pub identity: Identity,
    pub bytes: u64,
    pub files: u64,
}

/// A validated plan with paths in the form used for filesystem access.
#[derive(Debug)]
pub struct LoadedPlan {
    pub root: PathBuf,
    pub generated_at: String,
    pub exclusions: Vec<PathBuf>,
    pub candidates: Vec<Expected>,
    /// Size of all candidates when the plan was made.
    pub bytes: u64,
}

impl CleanupPlan {
    /// Captures the candidates of a scan.
    ///
    /// # Errors
    ///
    /// Fails if a path is not valid UTF-8.
    pub fn new(result: &ScanResult) -> Result<Self> {
        let excluded = result.skipped.iter().filter(|note| note.category == Category::Excluded);
        Ok(Self {
            kind: KIND.into(),
            schema_version: SCHEMA_VERSION,
            generated_at: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
            root: display_path(&result.root)?,
            complete: result.complete,
            exclusions: excluded.map(|note| display_path(&note.path)).collect::<Result<_>>()?,
            candidates: result
                .candidates
                .iter()
                .filter(|candidate| candidate.cleanup_refusal.is_none())
                .map(planned)
                .collect::<Result<_>>()?,
        })
    }

    /// Writes the plan, replacing only a file that is itself a cleanup plan.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be written or is something else.
    pub fn save(&self, path: &Path) -> Result<()> {
        if path.symlink_metadata().is_ok() {
            let text = fs::read_to_string(path).unwrap_or_default();
            if serde_json::from_str::<Self>(&text).is_err() {
                bail!("'{}' exists and is not a cleanup plan", path.display());
            }
        }
        write_atomically(path, &(serde_json::to_string_pretty(self)? + "\n"))
    }
}

fn planned(candidate: &Candidate) -> Result<PlannedCandidate> {
    let primary = candidate.primary();
    Ok(PlannedCandidate {
        path: display_path(&candidate.path)?,
        project: display_path(&primary.owner.path)?,
        technology: primary.technology,
        artifact: primary.artifact.clone(),
        reasons: primary.reasons.clone(),
        identity: candidate.identity,
        bytes: candidate.bytes,
        files: candidate.files,
    })
}

impl LoadedPlan {
    /// Reads and validates a plan without touching its candidates.
    ///
    /// # Errors
    ///
    /// Fails if the file is not a plan, or if any part of it is inconsistent.
    pub fn read(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("cannot read cleanup plan '{}'", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid cleanup plan '{}'", path.display()))
    }

    fn parse(text: &str) -> Result<Self> {
        let plan: CleanupPlan = serde_json::from_str(text)?;
        if plan.kind != KIND || plan.schema_version != SCHEMA_VERSION {
            bail!("unsupported kind '{}' or schema version {}", plan.kind, plan.schema_version);
        }
        humantime::parse_rfc3339(&plan.generated_at).context("invalid generation time")?;

        let written_root = absolute(&plan.root)?;
        let root = fs::canonicalize(&written_root)
            .with_context(|| format!("cannot access scan root '{}'", plan.root))?;
        if display_path(&root)? != plan.root {
            bail!("scan root '{}' is now reached through a link or path alias", plan.root);
        }
        // Rebuilding paths from the resolved root yields the form the scanner uses.
        let resolve = |text: &str| -> Result<PathBuf> {
            let path = absolute(text)?;
            let Ok(relative) = path.strip_prefix(&written_root) else {
                bail!("'{text}' is outside the scan root");
            };
            Ok(relative.components().fold(root.clone(), |path, part| path.join(part)))
        };

        let mut candidates = Vec::new();
        for candidate in &plan.candidates {
            let path = resolve(&candidate.path)?;
            let project = resolve(&candidate.project)?;
            if path == project || !path.starts_with(&project) {
                bail!("'{}' is not inside its project", candidate.path);
            }
            candidates.push(Expected {
                path,
                project,
                technology: candidate.technology,
                artifact: candidate.artifact.clone(),
                identity: candidate.identity,
            });
        }
        candidates.sort_by(|a, b| a.path.cmp(&b.path));
        if let Some(pair) = candidates.windows(2).find(|p| p[1].path.starts_with(&p[0].path)) {
            bail!("candidates overlap at '{}'", display_path(&pair[1].path)?);
        }
        Ok(Self {
            exclusions: plan.exclusions.iter().map(|path| resolve(path)).collect::<Result<_>>()?,
            bytes: plan.candidates.iter().fold(0, |sum, c| u64::saturating_add(sum, c.bytes)),
            root,
            generated_at: plan.generated_at,
            candidates,
        })
    }
}

/// Accepts only absolute paths already in their normal form.
fn absolute(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text);
    let is_normal = path
        .components()
        .all(|component| !matches!(component, Component::CurDir | Component::ParentDir));
    // Collecting components drops redundant separators and `.`, so a difference means an alias.
    let rebuilt: PathBuf = path.components().collect();
    if !path.is_absolute() || !is_normal || rebuilt.as_os_str() != path.as_os_str() {
        bail!("'{text}' is not a normalized absolute path");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn example(root: &Path) -> Result<Value> {
        let path = |name: &str| display_path(&root.join("app").join(name));
        Ok(json!({
            "kind": KIND,
            "schema_version": 1,
            "generated_at": "2026-12-20T18:00:00Z",
            "root": display_path(root)?,
            "complete": true,
            "exclusions": [],
            "candidates": [{
                "path": path("target")?,
                "project": display_path(&root.join("app"))?,
                "technology": "rust",
                "artifact": "target",
                "reasons": [],
                "identity": {"volume": 1, "index": 2, "created": null},
                "bytes": 3,
                "files": 1
            }]
        }))
    }

    #[test]
    fn altered_plans_are_rejected() -> Result<()> {
        // Nothing is created: only the root has to exist for a plan to be parsed.
        let root = fs::canonicalize(".")?;
        let valid = example(&root)?;
        assert_eq!(LoadedPlan::parse(&valid.to_string())?.candidates.len(), 1);

        let shown = display_path(&root)?;
        let separator = std::path::MAIN_SEPARATOR;
        let traversal = format!("{shown}{separator}app{separator}..{separator}x");
        let doubled = format!("{shown}{separator}app{separator}{separator}target");
        let candidate = "/candidates/0/path";
        for (pointer, value) in [
            ("/kind", json!("something")),
            ("/schema_version", json!(2)),
            ("/generated_at", json!("yesterday")),
            ("/root", json!("relative")),
            (candidate, json!("app/target")),
            (candidate, json!(traversal)),
            (candidate, json!(doubled)),
            (candidate, json!(display_path(&root.join("app"))?)),
            (candidate, json!(shown)),
            (candidate, json!(display_path(&root.join("other").join("target"))?)),
            ("/candidates/0/project", json!(display_path(&root.join("other"))?)),
            ("/candidates/0/technology", json!("cobol")),
            ("/candidates/0/identity", json!(null)),
        ] {
            let mut altered = valid.clone();
            *altered.pointer_mut(pointer).context("pointer")? = value.clone();
            assert!(LoadedPlan::parse(&altered.to_string()).is_err(), "{pointer} = {value}");
        }
        let mut unknown = valid.clone();
        unknown["force"] = json!(true);
        assert!(LoadedPlan::parse(&unknown.to_string()).is_err());
        let mut twice = valid.clone();
        let duplicate = twice["candidates"][0].clone();
        twice["candidates"].as_array_mut().context("array")?.push(duplicate);
        assert!(LoadedPlan::parse(&twice.to_string()).is_err());
        assert!(LoadedPlan::parse("{}").is_err());
        Ok(())
    }
}
