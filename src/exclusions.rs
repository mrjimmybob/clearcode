//! Export of artifact directories as exclusions for file-based backups.

use anyhow::{Result, bail};
use clap::ValueEnum;
use serde::Serialize;

use crate::report::{CandidateEntry, NoteEntry, ScanReport};

/// Conservative limit for a Windows command line, in UTF-16 code units.
const COMMAND_LIMIT: usize = 8_000;

/// Export format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ExportFormat {
    /// One absolute path per line
    #[default]
    Paths,
    /// JSON object with candidates, issues and a completeness flag
    Json,
    /// Robocopy `/XD` command-line fragment
    Robocopy,
}

#[derive(Debug, Serialize)]
struct Export<'a> {
    schema_version: u32,
    root: &'a str,
    complete: bool,
    totals: ExportTotals,
    candidates: &'a [CandidateEntry],
    issues: &'a [NoteEntry],
    skipped: &'a [NoteEntry],
}

#[derive(Debug, Serialize)]
struct ExportTotals {
    candidates: u64,
    candidate_files: u64,
    candidate_bytes: u64,
}

/// Renders the selected candidates.
///
/// # Errors
///
/// Fails if a path cannot be represented unambiguously in the format.
pub fn render(report: &ScanReport, format: ExportFormat) -> Result<String> {
    let paths = report.candidates.iter().map(|candidate| candidate.path.as_str());
    match format {
        ExportFormat::Paths => path_lines(paths),
        ExportFormat::Robocopy => robocopy(paths),
        ExportFormat::Json => {
            let export = Export {
                schema_version: report.schema_version,
                root: &report.root,
                complete: report.complete,
                totals: ExportTotals {
                    candidates: report.totals.candidates,
                    candidate_files: report.totals.candidate_files,
                    candidate_bytes: report.totals.candidate_bytes,
                },
                candidates: &report.candidates,
                issues: &report.issues,
                skipped: &report.skipped,
            };
            Ok(serde_json::to_string_pretty(&export)? + "\n")
        }
    }
}

fn path_lines<'a>(paths: impl Iterator<Item = &'a str>) -> Result<String> {
    let mut text = String::new();
    for path in paths {
        if path.contains(['\n', '\r']) {
            bail!("path contains a line break; use --format json: {path:?}");
        }
        text.push_str(path);
        text.push('\n');
    }
    Ok(text)
}

/// Builds `/XD "path" "path"`, or nothing without paths.
fn robocopy<'a>(paths: impl Iterator<Item = &'a str>) -> Result<String> {
    let mut text = String::new();
    for path in paths {
        // Quotes end the argument, `%` expands inside quotes in cmd, `*` and `?` are Robocopy
        // wildcards, and a final backslash would escape the closing quote.
        if path.contains(['"', '%', '*', '?'])
            || path.contains(char::is_control)
            || path.ends_with('\\')
        {
            bail!("path cannot be quoted safely for Robocopy; use --format json: {path:?}");
        }
        if text.is_empty() {
            text.push_str("/XD");
        }
        text.push_str(" \"");
        text.push_str(path);
        text.push('"');
    }
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

/// Whether a Robocopy fragment is too long for a normal Windows command line.
pub fn exceeds_command_limit(fragment: &str) -> bool {
    fragment.trim_end().encode_utf16().count() > COMMAND_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robocopy_fragment_is_quoted() -> Result<()> {
        assert_eq!(robocopy([].into_iter())?, "");
        assert_eq!(
            robocopy([r"D:\My Work\obj", r"D:\ñ\bin"].into_iter())?,
            "/XD \"D:\\My Work\\obj\" \"D:\\ñ\\bin\"\n"
        );
        for path in ["a\"b", "100%", "a*", "a?", "a\nb", "a\\"] {
            assert!(robocopy([path].into_iter()).is_err(), "{path}");
        }
        Ok(())
    }

    #[test]
    fn ambiguous_path_lines_are_rejected() {
        assert!(path_lines(["a\nb"].into_iter()).is_err());
    }

    #[test]
    fn command_limit_counts_utf16_units() {
        assert!(!exceeds_command_limit(&"ñ".repeat(8_000)));
        assert!(exceeds_command_limit(&"😀".repeat(4_001)));
    }
}
