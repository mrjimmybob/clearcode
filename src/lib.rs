//! Discovers software projects and measures their reproducible build artifacts.
//!
//! Everything in this crate is currently read-only: it enumerates directories and reads a few
//! manifests, and never follows links, runs tools or modifies the scanned tree.

pub mod cli;
pub mod config;
pub mod discovery;
pub mod fs_safety;
pub mod report;
pub mod rules;
pub mod scan;
pub mod technology;
