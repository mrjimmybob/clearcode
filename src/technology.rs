//! Stable technology identifiers.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// A technology that clearcode can detect. The serialized names are stable identifiers.
///
/// Declaration order is the tie-breaking order for candidates matched by several technologies.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ValueEnum,
)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lower")]
pub enum Technology {
    DotNet,
    Rust,
    JavaScript,
    NextJs,
    Nuxt,
    Cpp,
    Maven,
    Gradle,
    Python,
    Go,
    Dart,
    Elixir,
    Haskell,
    Zig,
    Gleam,
}

impl Technology {
    /// Human-readable name for text reports.
    pub fn label(self) -> &'static str {
        match self {
            Self::DotNet => ".NET",
            Self::Rust => "Rust",
            Self::JavaScript => "JavaScript",
            Self::NextJs => "Next.js",
            Self::Nuxt => "Nuxt",
            Self::Cpp => "C/C++",
            Self::Maven => "Maven",
            Self::Gradle => "Gradle",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::Dart => "Dart",
            Self::Elixir => "Elixir",
            Self::Haskell => "Haskell",
            Self::Zig => "Zig",
            Self::Gleam => "Gleam",
        }
    }
}
