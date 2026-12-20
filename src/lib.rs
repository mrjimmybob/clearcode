//! Discovers software projects and measures their reproducible build artifacts.
//!
//! Scanning only enumerates directories and reads a few manifests; it never follows links or runs
//! tools. Only [`cleanup`] removes anything: exactly the directories in a saved [`plan`], and only
//! where [`authorization`] permits it. [`native`] commands are planned but not run by the CLI.

pub mod authorization;
pub mod cleanup;
pub mod cli;
pub mod config;
pub mod discovery;
pub mod exclusions;
pub mod fs_safety;
pub mod native;
pub mod plan;
pub mod report;
pub mod rules;
pub mod scan;
pub mod technology;
