# clearcode

Finds software projects below a directory, identifies their reproducible build artifacts and
dependency caches, and measures how much space they use. Works on Windows and Linux and needs no
compilers, SDKs or package managers.

**Status:** `scan` and `projects` are implemented, and both are read-only. The `clean` and
`exclusions` commands described in [SPEC.md](SPEC.md) do not exist yet.

## Install

```text
cargo install --path .
```

## Use

```text
clearcode scan D:\Data\Projects
clearcode scan ~/Development --language rust --language dotnet
clearcode scan . --format json
clearcode scan . --verbose                 # all candidates, evidence and skipped paths
clearcode projects . --language dotnet
```

Common options: `--config PATH`, `--language ID`, `--project PATH`, `--exclude PATH`, `--jobs N`
and `--no-progress`. See `clearcode scan --help`.

- `--exclude` is relative to the scan root, or absolute.
- `--project` is relative to the working directory, then to the scan root. It selects the project
  at exactly that path, not projects nested below it.
- Filters restrict the listed projects and candidates. Scanned bytes, files and directories always
  describe the whole root, less exclusions.

Languages: `dotnet`, `rust`, `javascript`, `nextjs`, `nuxt`, `cpp`, `maven`, `gradle`, `python`,
`go`, `dart`, `elixir`, `haskell`, `zig`, `gleam`.

### What becomes a candidate

A directory needs an owning project *and* evidence of generated content; a name such as `bin` or
`target` is never enough. Near misses are explained by `--verbose`. An artifact is not a candidate
if anything inside it is Git metadata, explicitly excluded, unreadable, or on another filesystem.
Links, junctions and other directory reparse points are never followed.

Classification does not guarantee that a directory can be rebuilt. Review the list: checked-out
SDKs (for example emsdk or vcpkg) look like projects and may need their `node_modules`. Use
`--exclude` for those.

Sizes are logical file lengths, and hard links are counted once per entry, so the space actually
used on disk can differ.

### JSON

`--format json` writes `schema_version: 1` to stdout. Warnings and progress go to stderr. `issues`
lists problems; `skipped` lists paths deliberately left out. `complete` is false if anything could
not be read, in which case totals are partial. A reported path that is not valid UTF-8 makes the
report fail instead of being altered.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success, including no candidates |
| 1 | Fatal error, such as an invalid root or configuration |
| 2 | Partial scan because of access errors, or invalid arguments |

## Configuration

Optional. `--config PATH` is used if given, otherwise `%APPDATA%\clearcode\config.toml` on Windows,
or `$XDG_CONFIG_HOME/clearcode/config.toml` (default `~/.config`) on Linux. Files inside scanned
projects are never loaded.

```toml
[scan]
exclude = ["vendor-experiments", "archives"]  # added to --exclude
jobs = 8                                       # --jobs wins

[rules]
disabled = ["python", "gradle"]  # built-in artifact rules only; projects are still listed

[[custom_rules]]
id = "internal-cmake-output"
language = "cpp"
markers = ["CMakeLists.txt"]
directories = ["build-custom"]
required_entries = ["CMakeCache.txt", "CMakeFiles"]
```

In a custom rule, `markers` are file names or globs in the project root (any may match),
`directories` are literal project-relative paths, and all `required_entries` must exist inside the
directory. Without `required_entries`, the marker and exact path alone classify the directory.
A matching marker also makes the directory a project of that language. Custom rules cannot override
the Git, link or filesystem protections.

## Development

```text
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Dependencies: `clap` (arguments), `rayon` (bounded parallel walk), `serde`, `serde_json` and `toml`
(reports and configuration), `glob` (custom markers), `comfy-table` and `indicatif` (terminal
output), `anyhow` (errors), `tempfile` (tests).

Mount-point boundaries on Linux have no automated test because creating one needs privileges.
