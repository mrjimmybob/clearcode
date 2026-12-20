//! Command-line parsing and dispatch.

use std::io::{self, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};
use serde::Serialize;

use crate::config::Config;
use crate::discovery::Progress;
use crate::report::{self, ProjectsReport, ScanReport};
use crate::scan::{ScanRequest, ScanResult, scan};
use crate::technology::Technology;

/// Find software projects and measure their reproducible build artifacts.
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
    /// Only select the project at exactly this path (repeatable)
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
            let result = common.scan(true)?;
            let report = ScanReport::new(&result)?;
            report::print_issues(&report.issues, verbose);
            print(format, &report, |out| report.write_text(out, top, verbose))?;
            Ok(exit_code(&result))
        }
        Some(Command::Projects { common, format }) => {
            let result = common.scan(false)?;
            let report = ProjectsReport::new(&result)?;
            report::print_issues(&report.issues, false);
            print(format, &report, |out| report.write_text(out))?;
            Ok(exit_code(&result))
        }
    }
}

impl CommonArgs {
    fn scan(self, measure: bool) -> Result<ScanResult> {
        let config = Config::load(self.config.as_deref())?;
        let request = ScanRequest {
            root: self.path,
            languages: self.language,
            projects: self.project,
            excludes: self.exclude,
            jobs: self.jobs,
            measure,
        };
        let progress = Arc::new(Progress::default());
        let show = !self.no_progress && io::stderr().is_terminal();
        let bar = show.then(|| progress_bar(Arc::clone(&progress)));
        let result = scan(&request, &config, &progress);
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
    let mut out = io::BufWriter::new(io::stdout().lock());
    match format {
        Format::Text => text(&mut out),
        Format::Json => serde_json::to_writer_pretty(&mut out, report)
            .map_err(io::Error::from)
            .and_then(|()| writeln!(out)),
    }
    .and_then(|()| out.flush())
    .context("cannot write report")
}

fn exit_code(result: &ScanResult) -> ExitCode {
    ExitCode::from(if result.complete { 0 } else { 2 })
}
