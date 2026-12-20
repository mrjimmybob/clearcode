# clearcode

Finds software projects below a directory, identifies their reproducible build artifacts and
dependency caches, measures how much space they use, and removes them through a plan that you
review first. It can also export them as exclusions for backups. Works on Windows and Linux and
needs no compilers, SDKs or package managers.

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
clearcode exclusions D:\Data\Projects --format robocopy
```

Common options: `--config PATH`, `--language ID`, `--project PATH`, `--exclude PATH`, `--jobs N`
and `--no-progress`. See `clearcode scan --help`.

- `--exclude` is relative to the scan root, or absolute.
- `--project` is relative to the working directory, then to the scan root. It selects that project and
  all projects nested below it, such as the projects of a .NET solution.
- Filters restrict the listed projects and candidates. Scanned bytes, files and directories always
  describe the whole root, less exclusions.

Languages: `dotnet`, `rust`, `javascript`, `nextjs`, `nuxt`, `cpp`, `maven`, `gradle`, `python`,
`go`, `dart`, `elixir`, `haskell`, `zig`, `gleam`.

## Clean up

Only `clearcode apply` removes anything. It takes three steps:

1. **Allow a location.** Put the directory that holds your projects in a configuration file. Without
   this, nothing can be removed.

   ```toml
   # cleanup.toml
   [scan]
   exclude = ["Development/emsdk"]   # installed toolchains that look like projects

   [safety]
   allowed_roots = ['D:\Data\Projects']
   ```

2. **Make a plan and review it.** This changes nothing.

   ```text
   clearcode clean D:\Data\Projects --config cleanup.toml --save-plan plan.json
   ```

3. **Apply it.**

   ```text
   clearcode apply plan.json --config cleanup.toml
   ```

**Removal is permanent** and does not use the recycle bin. Later builds may need network access to
download dependencies again.

`apply` removes only directories listed in the plan and never looks for more. Each one is checked
again first, and skipped if it was replaced, is no longer recognized as an artifact, or now contains
something protected. If any candidate is outside the allowed roots, the whole plan is refused.
Locked or inaccessible files are reported; applying the same plan again continues where it stopped.
Plans go stale: make a new one after a restart or when many candidates are skipped.

These locations can never be cleaned, whatever the configuration says: volume roots, home
directories and their parents, system directories, Program Files, AppData and other application data
(including hidden directories directly in a home directory), and Git metadata. A development
directory inside your home directory is fine if you allow it explicitly.

Links and junctions inside an artifact are removed without touching what they point to.

`clean --method native` shows the equivalent `cargo clean`, `dotnet clean` and similar commands.
Running them is disabled for now, because build tools can change files outside the listed directories.

## Backup exclusions

```text
clearcode exclusions D:\Data\Projects --format paths
clearcode exclusions D:\Data\Projects --format json --output exclusions.json
clearcode exclusions D:\Data\Projects --format robocopy --output exclusions.txt
```

`robocopy` produces a `/XD "..." "..."` fragment for a `cmd` command line. With many projects it gets
longer than Windows allows; clearcode warns, and you can split the backup by independent source
directories using `paths` or `json`. Do not work around it with several mirror runs to the same
destination that use different exclusions. An incomplete scan exports nothing, except JSON on stdout
with `"complete": false`.

## What becomes a candidate

A directory needs an owning project *and* evidence of generated content; a name such as `bin` or
`target` is never enough. Near misses are explained by `--verbose`. An artifact is not a candidate
if anything inside it is Git metadata, explicitly excluded, unreadable, or on another filesystem.
Links, junctions and other directory reparse points are never followed.

Classification does not guarantee that a directory can be rebuilt. Review the plan: checked-out
SDKs (for example emsdk or vcpkg) look like projects and may need their `node_modules`. Use
`--exclude` for those.

Sizes are logical file lengths, and hard links are counted once per entry, so the space actually
used on disk can differ.

## JSON

`--format json` writes `schema_version: 1` to stdout. Warnings and progress go to stderr. `issues`
lists problems; `skipped` lists paths deliberately left out. `complete` is false if anything could
not be read, in which case totals are partial. A reported path that is not valid UTF-8 makes the
report fail instead of being altered.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success, including no candidates |
| 1 | Fatal error, such as an invalid root, configuration or plan, or missing authorization |
| 2 | Partial result: access errors, or failed or skipped candidates; also invalid arguments |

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

[safety]
allowed_roots = []  # absolute directories below which `apply` may remove artifacts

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

`cargo test` runs only tests that remove nothing but their own fixtures. Tests of `apply` are ignored
by default and refuse to run outside a disposable environment. **Never run them on a real machine.**
Use these scripts:

```text
scripts/test-linux-isolated.sh        # everything, in a Podman or Docker container
scripts/test-windows-sandbox.ps1      # destructive tests, in Windows Sandbox
```

Dependencies: `clap` (arguments), `rayon` (bounded parallel walk), `serde`, `serde_json` and `toml`
(reports, plans and configuration), `glob` (custom markers), `comfy-table` and `indicatif` (terminal
output), `humantime` (plan times), `tempfile` (atomic file writes and tests), `anyhow` (errors),
`known-folders` and `winapi-util` (Windows system locations and file identity).
