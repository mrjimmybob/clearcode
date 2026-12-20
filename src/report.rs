//! JSON and text presentation of scan results.

use std::collections::BTreeMap;
use std::io::{self, Write};

use anyhow::Result;
use comfy_table::{CellAlignment, Table, presets};
use serde::Serialize;

use crate::discovery::{Candidate, Category, Note, Project};
use crate::fs_safety::display_path;
use crate::scan::ScanResult;
use crate::technology::Technology;

const SCHEMA_VERSION: u32 = 1;
/// Issues printed without `--verbose`.
const ISSUE_LIMIT: usize = 20;

/// Serializable result of `scan`.
#[derive(Debug, Serialize)]
pub struct ScanReport {
    pub schema_version: u32,
    pub root: String,
    pub complete: bool,
    pub duration_ms: u64,
    pub totals: Totals,
    pub projects_by_technology: BTreeMap<Technology, u64>,
    pub projects: Vec<ProjectEntry>,
    pub candidates: Vec<CandidateEntry>,
    pub breakdown: Vec<BreakdownEntry>,
    pub issues: Vec<NoteEntry>,
    /// Paths intentionally left out or left alone.
    pub skipped: Vec<NoteEntry>,
}

/// Serializable result of `projects`.
#[derive(Debug, Serialize)]
pub struct ProjectsReport {
    pub schema_version: u32,
    pub root: String,
    pub complete: bool,
    pub duration_ms: u64,
    pub totals: ProjectTotals,
    pub projects_by_technology: BTreeMap<Technology, u64>,
    pub projects: Vec<ProjectEntry>,
    pub issues: Vec<NoteEntry>,
}

/// Totals of a `scan` report. Bytes, files and directories always describe the whole root.
#[derive(Debug, Serialize)]
pub struct Totals {
    pub bytes: u64,
    pub files: u64,
    pub directories: u64,
    pub projects: u64,
    pub candidate_bytes: u64,
    pub candidate_files: u64,
    pub candidates: u64,
    pub remaining_bytes: u64,
}

/// Totals of a `projects` report.
#[derive(Debug, Serialize)]
pub struct ProjectTotals {
    pub projects: u64,
}

/// A project root.
#[derive(Debug, Serialize)]
pub struct ProjectEntry {
    pub path: String,
    pub technologies: Vec<Technology>,
    pub markers: Vec<String>,
}

/// A selected artifact directory.
#[derive(Debug, Serialize)]
pub struct CandidateEntry {
    pub path: String,
    pub project: String,
    pub technology: Technology,
    pub technologies: Vec<Technology>,
    pub artifact: String,
    pub reasons: Vec<String>,
    pub bytes: u64,
    pub files: u64,
}

/// Candidates grouped by primary technology and artifact.
#[derive(Debug, Serialize)]
pub struct BreakdownEntry {
    pub technology: Technology,
    pub artifact: String,
    pub candidates: u64,
    pub files: u64,
    pub bytes: u64,
}

/// An issue or intentional skip.
#[derive(Debug, Serialize)]
pub struct NoteEntry {
    pub path: String,
    pub category: Category,
    pub message: String,
}

impl ScanReport {
    /// Builds the report.
    ///
    /// # Errors
    ///
    /// Fails if a reported path is not valid UTF-8, rather than emitting an altered path.
    pub fn new(result: &ScanResult) -> Result<Self> {
        let candidates = convert(&result.candidates, candidate_entry)?;
        let breakdown = breakdown(&candidates);
        let candidate_bytes = candidates.iter().map(|c| c.bytes).sum();
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            root: display_path(&result.root)?,
            complete: result.complete,
            duration_ms: millis(result),
            totals: Totals {
                bytes: result.bytes,
                files: result.files,
                directories: result.directories,
                projects: result.projects.len() as u64,
                candidate_bytes,
                candidate_files: candidates.iter().map(|c| c.files).sum(),
                candidates: candidates.len() as u64,
                remaining_bytes: result.bytes.saturating_sub(candidate_bytes),
            },
            projects_by_technology: count_projects(result),
            projects: convert(&result.projects, |project| project_entry(project))?,
            candidates,
            breakdown,
            issues: convert(&result.issues, note_entry)?,
            skipped: convert(&result.skipped, note_entry)?,
        })
    }

    /// Writes the human-readable report.
    pub fn write_text(&self, out: &mut dyn Write, top: usize, verbose: bool) -> io::Result<()> {
        let totals = &self.totals;
        let partial = if self.complete { "" } else { " (partial: some paths were unreadable)" };
        writeln!(out, "Root: {}", self.root)?;
        writeln!(out, "Projects: {}", count(totals.projects))?;
        writeln!(
            out,
            "Scanned: {} | {} files | {} directories{partial}\n",
            size(totals.bytes),
            count(totals.files),
            count(totals.directories)
        )?;
        self.write_technologies(out)?;
        self.write_breakdown(out)?;
        writeln!(out, "Total reclaimable: {}{partial}", size(totals.candidate_bytes))?;
        writeln!(out, "Remaining:         {}{partial}", size(totals.remaining_bytes))?;
        self.write_largest(out, top)?;
        if verbose {
            self.write_details(out)?;
        } else if !self.skipped.is_empty() {
            writeln!(out, "\nSkipped paths: {} (--verbose lists them)", self.skipped.len())?;
        }
        let state = if self.complete { "complete" } else { "INCOMPLETE" };
        let seconds = self.duration_ms as f64 / 1000.0;
        writeln!(out, "\nScan {state} in {seconds:.1}s. No files removed.")
    }

    fn write_technologies(&self, out: &mut dyn Write) -> io::Result<()> {
        // Projects per technology, then additive candidate totals by primary technology.
        let mut rows: BTreeMap<Technology, [u64; 4]> = BTreeMap::new();
        for (technology, projects) in &self.projects_by_technology {
            rows.entry(*technology).or_default()[0] = *projects;
        }
        for entry in &self.breakdown {
            let row = rows.entry(entry.technology).or_default();
            row[1] += entry.candidates;
            row[2] += entry.files;
            row[3] += entry.bytes;
        }
        if rows.is_empty() {
            return Ok(());
        }
        let mut rows: Vec<_> = rows.into_iter().collect();
        rows.sort_by_key(|(technology, row)| (std::cmp::Reverse(row[3]), *technology));
        let mut table = table(&["Technology", "Projects", "Candidates", "Files", "Reclaimable"], 1);
        for (technology, [projects, candidates, files, bytes]) in rows {
            table.add_row([
                technology.label().to_owned(),
                count(projects),
                count(candidates),
                count(files),
                size(bytes),
            ]);
        }
        writeln!(out, "{table}\n")
    }

    fn write_breakdown(&self, out: &mut dyn Write) -> io::Result<()> {
        if self.breakdown.is_empty() {
            return Ok(());
        }
        let mut rows: Vec<_> = self.breakdown.iter().collect();
        rows.sort_by_key(|entry| std::cmp::Reverse(entry.bytes));
        let mut table = table(&["Artifact", "Technology", "Candidates", "Files", "Size"], 2);
        for entry in rows {
            table.add_row([
                entry.artifact.clone(),
                entry.technology.label().to_owned(),
                count(entry.candidates),
                count(entry.files),
                size(entry.bytes),
            ]);
        }
        writeln!(out, "{table}\n")
    }

    fn write_largest(&self, out: &mut dyn Write, top: usize) -> io::Result<()> {
        let mut largest: Vec<_> = self.candidates.iter().collect();
        largest.sort_by_key(|candidate| std::cmp::Reverse(candidate.bytes));
        largest.truncate(top);
        if largest.is_empty() {
            return Ok(());
        }
        writeln!(out, "Largest candidates:")?;
        for candidate in largest {
            let evidence = candidate.reasons.last().map_or("", String::as_str);
            writeln!(
                out,
                "  {:>10}  {}  [{}; {evidence}]",
                size(candidate.bytes),
                candidate.path,
                candidate.technology.label()
            )?;
            writeln!(out, "  {:>10}  owner: {}", "", candidate.project)?;
        }
        Ok(())
    }

    fn write_details(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(out, "\nAll candidates:")?;
        for candidate in &self.candidates {
            writeln!(out, "  {}  ({})", candidate.path, size(candidate.bytes))?;
            writeln!(out, "    evidence: {}", candidate.reasons.join("; "))?;
        }
        writeln!(out, "\nSkipped paths:")?;
        for note in &self.skipped {
            writeln!(out, "  {}  [{}]", note.path, note.message)?;
        }
        Ok(())
    }
}

impl ProjectsReport {
    /// Builds the report. Fails if a reported path is not valid UTF-8.
    pub fn new(result: &ScanResult) -> Result<Self> {
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            root: display_path(&result.root)?,
            complete: result.complete,
            duration_ms: millis(result),
            totals: ProjectTotals { projects: result.projects.len() as u64 },
            projects_by_technology: count_projects(result),
            projects: convert(&result.projects, |project| project_entry(project))?,
            issues: convert(&result.issues, note_entry)?,
        })
    }

    /// Writes the human-readable report.
    pub fn write_text(&self, out: &mut dyn Write) -> io::Result<()> {
        writeln!(out, "Root: {}", self.root)?;
        for project in &self.projects {
            let technologies: Vec<_> = project.technologies.iter().map(|t| t.label()).collect();
            let markers = project.markers.join(", ");
            writeln!(out, "  {}  [{}]  {markers}", project.path, technologies.join(", "))?;
        }
        let partial = if self.complete { "" } else { " (partial: some paths were unreadable)" };
        writeln!(out, "Projects: {}{partial}", count(self.totals.projects))
    }
}

/// Prints issues to stderr, abbreviated unless `verbose` is set.
pub fn print_issues(issues: &[NoteEntry], verbose: bool) {
    let limit = if verbose { usize::MAX } else { ISSUE_LIMIT };
    for issue in issues.iter().take(limit) {
        eprintln!("warning: {}: {}", issue.path, issue.message);
    }
    if issues.len() > limit {
        eprintln!("warning: {} more issues not shown", issues.len() - limit);
    }
}

fn convert<T, U>(items: &[T], convert: impl Fn(&T) -> Result<U>) -> Result<Vec<U>> {
    items.iter().map(convert).collect()
}

fn project_entry(project: &Project) -> Result<ProjectEntry> {
    let mut markers: Vec<_> = project.markers.iter().map(|(_, marker)| marker.clone()).collect();
    markers.sort();
    markers.dedup();
    Ok(ProjectEntry {
        path: display_path(&project.path)?,
        technologies: project.technologies(),
        markers,
    })
}

fn candidate_entry(candidate: &Candidate) -> Result<CandidateEntry> {
    let primary = &candidate.matches[candidate.primary];
    let mut technologies: Vec<_> = candidate.matches.iter().map(|m| m.technology).collect();
    technologies.sort_unstable();
    technologies.dedup();
    // Primary evidence last, where the text report looks for the most telling reason.
    let others = candidate.matches.iter().enumerate().filter(|(i, _)| *i != candidate.primary);
    let mut reasons: Vec<String> = Vec::new();
    for reason in others.map(|(_, m)| m).chain([primary]).flat_map(|m| &m.reasons) {
        if !reasons.contains(reason) {
            reasons.push(reason.clone());
        }
    }
    Ok(CandidateEntry {
        path: display_path(&candidate.path)?,
        project: display_path(&primary.owner.path)?,
        technology: primary.technology,
        technologies,
        artifact: primary.artifact.clone(),
        reasons,
        bytes: candidate.bytes,
        files: candidate.files,
    })
}

fn note_entry(note: &Note) -> Result<NoteEntry> {
    Ok(NoteEntry {
        path: display_path(&note.path)?,
        category: note.category,
        message: note.message.clone(),
    })
}

fn breakdown(candidates: &[CandidateEntry]) -> Vec<BreakdownEntry> {
    let mut groups: BTreeMap<(Technology, &str), [u64; 3]> = BTreeMap::new();
    for candidate in candidates {
        let group = groups.entry((candidate.technology, &candidate.artifact)).or_default();
        group[0] += 1;
        group[1] += candidate.files;
        group[2] += candidate.bytes;
    }
    groups
        .into_iter()
        .map(|((technology, artifact), [candidates, files, bytes])| BreakdownEntry {
            technology,
            artifact: artifact.to_owned(),
            candidates,
            files,
            bytes,
        })
        .collect()
}

fn count_projects(result: &ScanResult) -> BTreeMap<Technology, u64> {
    let mut counts = BTreeMap::new();
    for technology in result.projects.iter().flat_map(|project| project.technologies()) {
        *counts.entry(technology).or_default() += 1;
    }
    counts
}

fn millis(result: &ScanResult) -> u64 {
    u64::try_from(result.duration.as_millis()).unwrap_or(u64::MAX)
}

fn table(header: &[&str], text_columns: usize) -> Table {
    let mut table = Table::new();
    table.load_style(presets::NOTHING).set_header(header);
    for column in table.column_iter_mut().skip(text_columns) {
        column.set_cell_alignment(CellAlignment::Right);
    }
    table
}

/// Formats bytes with binary units.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 would otherwise be rounded up to "1024.0".
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Formats a count with thousands separators.
pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_binary_units() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(size(366 << 30), "366.0 GiB");
    }

    #[test]
    fn counts_are_grouped() {
        assert_eq!(count(7), "7");
        assert_eq!(count(1_120_420), "1,120,420");
        assert_eq!(count(100_000), "100,000");
    }
}
