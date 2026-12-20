//! Command-line parsing and dispatch.

use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};
use serde::Serialize;

use crate::authorization::{Authorizer, ProtectedLocations};
use crate::cleanup::{self, Outcome, Status};
use crate::config::Config;
use crate::discovery::{Candidate, Category, Note, Progress};
use crate::exclusions::{self, ExportFormat};
use crate::fs_safety::write_atomically;
use crate::native;
use crate::plan::{CleanupPlan, LoadedPlan};
use crate::report::{self, ProjectsReport, ScanReport};
use crate::scan::{ScanRequest, ScanResult, Scanner};
use crate::technology::Technology;

/// Find software projects, and measure, clean or export their reproducible build artifacts.
#[derive(Debug, Parser)]
#[command(version, about)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Measure projects and their reclaimable artifacts (read-only)
    Scan {
        #[command(flatten)]
        common: CommonArgs,
        /// Output format
        #[arg(long, value_enum, default_value_t)]
        format: Format,
        /// Number of largest candidates to show in text output
        #[arg(long, value_name = "N", default_value_t = 20)]
        top: usize,
        /// List every candidate with its evidence, and every skipped path
        #[arg(long)]
        verbose: bool,
    },
    /// List detected projects (read-only)
    Projects {
        #[command(flatten)]
        common: CommonArgs,
        /// Output format
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Preview cleanup and optionally save it as a plan (removes nothing)
    Clean(CleanArgs),
    /// Permanently remove the directories in a saved plan, where the configuration allows it
    Apply(ApplyArgs),
    /// Export artifact directories as backup exclusions (read-only)
    Exclusions {
        #[command(flatten)]
        common: CommonArgs,
        /// Output format
        #[arg(long, value_enum, default_value_t)]
        format: ExportFormat,
        /// Write to this file instead of stdout
        #[arg(long, value_name = "PATH")]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
struct CommonArgs {
    /// Directory to scan
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Use this TOML configuration file
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Only select this technology (repeatable)
    #[arg(long, value_enum, value_name = "LANGUAGE")]
    language: Vec<Technology>,
    /// Only select the project at this path and projects nested below it (repeatable)
    #[arg(long, value_name = "PATH")]
    project: Vec<PathBuf>,
    /// Skip a subtree, relative to the scan root or absolute (repeatable)
    #[arg(long, value_name = "PATH")]
    exclude: Vec<PathBuf>,
    /// Maximum parallel filesystem workers [default: available parallelism]
    #[arg(long, value_name = "N")]
    jobs: Option<NonZeroUsize>,
    /// Disable the progress indicator
    #[arg(long)]
    no_progress: bool,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
enum Format {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Args)]
struct CleanArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Save the exact candidates as a plan for `clearcode apply`
    #[arg(long, value_name = "FILE")]
    save_plan: Option<PathBuf>,
    /// Preview deleting directories, or the build tools' own clean commands
    #[arg(long, value_enum, default_value_t)]
    method: Method,
    /// Show owners, full evidence and skipped paths
    #[arg(long)]
    verbose: bool,
}

#[derive(Debug, Args)]
struct ApplyArgs {
    /// Cleanup plan written by `clearcode clean --save-plan`
    plan: PathBuf,
    /// Use this TOML configuration file
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Maximum parallel filesystem workers [default: available parallelism]
    #[arg(long, value_name = "N")]
    jobs: Option<NonZeroUsize>,
    /// List every result, not only failures and skips
    #[arg(long)]
    verbose: bool,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
enum Method {
    /// Delete classified directories
    #[default]
    Direct,
    /// Tools such as `cargo clean`; preview only, running them is disabled
    Native,
}

/// Runs the selected command and returns its exit code.
///
/// # Errors
///
/// Returns fatal errors, which correspond to exit code 1.
pub fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        None => {
            Cli::command().print_help().context("cannot write help")?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Scan { common, format, top, verbose }) => {
            let config = common.config()?;
            let result = common.scan(&common.scanner(&config, true)?)?;
            let report = ScanReport::new(&result)?;
            report::print_issues(&report.issues, verbose);
            print(format, &report, |out| report.write_text(out, top, verbose))?;
            Ok(exit_code(result.complete))
        }
        Some(Command::Projects { common, format }) => {
            let config = common.config()?;
            let result = common.scan(&common.scanner(&config, false)?)?;
            let report = ProjectsReport::new(&result)?;
            report::print_issues(&report.issues, false);
            print(format, &report, |out| report.write_text(out))?;
            Ok(exit_code(result.complete))
        }
        Some(Command::Clean(arguments)) => clean(&arguments),
        Some(Command::Apply(arguments)) => apply(&arguments),
        Some(Command::Exclusions { common, format, output }) => {
            export(&common, format, output.as_deref())
        }
    }
}

fn clean(arguments: &CleanArgs) -> Result<ExitCode> {
    let CleanArgs { common, save_plan, method, verbose } = arguments;
    if matches!(method, Method::Native) && save_plan.is_some() {
        bail!("only direct cleanup can be saved as a plan");
    }
    let config = common.config()?;
    let mut result = common.scan(&common.scanner(&config, true)?)?;
    set_aside_protected(&mut result)?;
    let report = ScanReport::new(&result)?;
    report::print_issues(&report.issues, *verbose);
    if matches!(method, Method::Native) {
        let plan = native::Plan::new(&result)?;
        show(|out| report::write_native_preview(out, &plan))?;
        return Ok(exit_code(result.complete));
    }
    show(|out| report.write_cleanup_preview(out, *verbose))?;
    if let Some(path) = save_plan {
        // A mistyped exclusion must not lead to removing what it was meant to protect.
        if result.issues.iter().any(|issue| issue.category == Category::Selection) {
            bail!("plan not saved because an exclusion matched nothing; correct or remove it");
        }
        CleanupPlan::new(&result)?.save(path)?;
        eprintln!("Saved plan to {}", path.display());
    }
    print_authorization(&config, &result);
    Ok(exit_code(result.complete))
}

/// Moves candidates in protected locations to the skipped list, so they never enter a plan.
fn set_aside_protected(result: &mut ScanResult) -> Result<()> {
    let protected = ProtectedLocations::detect()?;
    let candidates = std::mem::take(&mut result.candidates);
    for candidate in candidates {
        match protected.reason(&candidate.path) {
            None => result.candidates.push(candidate),
            Some(reason) => result.skipped.push(Note {
                message: format!("not a candidate: {reason}"),
                category: Category::Protected,
                path: candidate.path,
            }),
        }
    }
    result.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(())
}

/// Tells in advance whether the current configuration would let the candidates be removed.
fn print_authorization(config: &Config, result: &ScanResult) {
    let authorizer = ProtectedLocations::detect().and_then(|p| Authorizer::new(config, p));
    let refused = match authorizer {
        Err(error) => {
            eprintln!("note: this configuration does not permit cleanup: {error:#}");
            return;
        }
        Ok(authorizer) => {
            let is_refused = |c: &&Candidate| authorizer.check_path(&c.path).is_err();
            result.candidates.iter().filter(is_refused).count()
        }
    };
    if refused > 0 {
        eprintln!("note: {refused} candidates are outside the allowed roots; apply will refuse");
    }
}

fn apply(arguments: &ApplyArgs) -> Result<ExitCode> {
    let config = Config::load(arguments.config.as_deref())?;
    // Permission is settled before the plan is even looked at.
    let authorizer = Authorizer::new(&config, ProtectedLocations::detect()?)?;
    let plan = LoadedPlan::read(&arguments.plan)?;
    let request = ScanRequest {
        root: plan.root.clone(),
        excludes: plan.exclusions.clone(),
        jobs: arguments.jobs,
        measure: true,
        ..ScanRequest::default()
    };
    let scanner = Scanner::new(&request, &config)?;
    let refuse = |refusals: Vec<String>| {
        report::print_refusals(&refusals);
        anyhow!("plan refused and nothing removed: {} unauthorized candidates", refusals.len())
    };
    cleanup::authorize(&authorizer, &plan.candidates).map_err(refuse)?;
    show(|out| report::write_plan(out, &plan))?;
    let outcomes = cleanup::remove_all(&scanner, &authorizer, &plan.candidates).map_err(refuse)?;
    show(|out| report::write_outcomes(out, &outcomes, arguments.verbose))?;
    let is_success =
        |outcome: &Outcome| matches!(outcome.status, Status::Done | Status::AlreadyGone);
    Ok(exit_code(outcomes.iter().all(is_success)))
}

fn export(common: &CommonArgs, format: ExportFormat, output: Option<&Path>) -> Result<ExitCode> {
    let config = common.config()?;
    let result = common.scan(&common.scanner(&config, true)?)?;
    let report = ScanReport::new(&result)?;
    report::print_issues(&report.issues, false);
    // Only JSON can say that it is partial, and a partial result never replaces a file.
    if !result.complete && (format != ExportFormat::Json || output.is_some()) {
        eprintln!("error: the scan is incomplete, so nothing was exported");
        return Ok(exit_code(false));
    }
    let content = exclusions::render(&report, format)?;
    if format == ExportFormat::Robocopy && exclusions::exceeds_command_limit(&content) {
        eprintln!(
            "warning: the fragment is too long for a normal Windows command line; use --format \
             paths or json and split the backup by independent source subtrees"
        );
    }
    match output {
        Some(path) => write_atomically(path, &content)?,
        None => show(|out| out.write_all(content.as_bytes()))?,
    }
    Ok(exit_code(result.complete))
}

impl CommonArgs {
    fn config(&self) -> Result<Config> {
        Config::load(self.config.as_deref())
    }

    fn scanner<'a>(&self, config: &'a Config, measure: bool) -> Result<Scanner<'a>> {
        let request = ScanRequest {
            root: self.path.clone(),
            languages: self.language.clone(),
            projects: self.project.clone(),
            excludes: self.exclude.clone(),
            jobs: self.jobs,
            measure,
        };
        Scanner::new(&request, config)
    }

    fn scan(&self, scanner: &Scanner<'_>) -> Result<ScanResult> {
        let progress = Arc::new(Progress::default());
        let show = !self.no_progress && io::stderr().is_terminal();
        let bar = show.then(|| progress_bar(Arc::clone(&progress)));
        let result = scanner.scan(&progress);
        if let Some(bar) = bar {
            bar.finish_and_clear();
        }
        result
    }
}

fn progress_bar(progress: Arc<Progress>) -> ProgressBar {
    let style = ProgressStyle::default_spinner().with_key(
        "counters",
        move |_: &indicatif::ProgressState, out: &mut dyn std::fmt::Write| {
            let load = |counter: &std::sync::atomic::AtomicU64| counter.load(Ordering::Relaxed);
            // A failed write only affects this transient display.
            let _ = write!(
                out,
                "{} directories, {} files, {}",
                report::count(load(&progress.directories)),
                report::count(load(&progress.files)),
                report::size(load(&progress.bytes))
            );
        },
    );
    let style = match style.clone().template("{spinner} Scanning: {counters}") {
        Ok(with_counters) => with_counters,
        Err(_) => style,
    };
    let bar = ProgressBar::new_spinner().with_style(style);
    bar.enable_steady_tick(Duration::from_millis(150));
    bar
}

fn print(
    format: Format,
    report: &impl Serialize,
    text: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<()> {
    show(|out| match format {
        Format::Text => text(out),
        Format::Json => {
            serde_json::to_writer_pretty(&mut *out, report)?;
            writeln!(out)
        }
    })
}

/// Writes to stdout and flushes, so a plan is visible before it is carried out.
fn show(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    write(&mut out).and_then(|()| out.flush()).context("cannot write output")
}

fn exit_code(complete: bool) -> ExitCode {
    ExitCode::from(if complete { 0 } else { 2 })
}
