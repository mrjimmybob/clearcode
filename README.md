# clearcode

Finds software projects below a directory, identifies their reproducible build artifacts and
dependency caches, and measures how much space they use. Its main purpose is to keep that data out
of backups: it writes an exclusion list for [Rclone](https://rclone.org/). It can also free local
disk space, but only in projects that explicitly allow it, through a plan that you review first.
Works on Windows and Linux and needs no compilers, SDKs or package managers.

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
clearcode projects . --language dotnet   # with each project's policy
clearcode setup D:\Data\Projects\Development --keep
clearcode exclusions D:\Data\Projects --output D:\Data\projects-exclusions.txt
```

Common options of `scan`, `projects`, `setup`, `clean` and `exclusions`: `--config PATH`,
`--language ID`, `--project PATH`, `--exclude PATH`, `--jobs N` and `--no-progress`. See
`clearcode scan --help`.

- `--exclude` is relative to the scan root, or absolute.
- `--project` is relative to the working directory, then to the scan root. It selects that project and
  all projects nested below it, such as the projects of a .NET solution.
- Filters restrict the listed projects and candidates. Scanned bytes, files and directories always
  describe the whole root, less exclusions.

Languages: `dotnet`, `rust`, `javascript`, `nextjs`, `nuxt`, `cpp`, `maven`, `gradle`, `python`,
`go`, `dart`, `elixir`, `haskell`, `zig`, `gleam`.

## Project policies

Each project decides for itself, with a file named `.clearcode` in its root:

```toml
cleanup = false           # may clearcode remove this project's artifacts? Default: false
exclude_artifacts = true  # leave its artifacts out of backups? Default: true
```

Both fields are optional, and an empty file is valid. The two settings are independent: you can
exclude a project's `bin` and `obj` from backups without ever allowing them to be removed, or
keep a `target` directory in backups and still clean it locally.

| `.clearcode` | Cleanup | Artifacts excluded from backups |
|---|---|---|
| none | no | yes, unless an enclosing project's policy says otherwise |
| empty, or `cleanup` omitted | no | as set, default yes |
| `cleanup = true` | yes, subject to every other safeguard | as set, default yes |
| invalid or unreadable | no | no |

- **Cleanup permission is never inherited.** The project that owns an artifact must say
  `cleanup = true` itself. A nested project with its own `cleanup = true` is eligible whatever its
  parent says.
- **Backup exclusion is inherited** by nested projects without a `.clearcode` of their own, from
  the nearest enclosing project whose policy is valid. A nested project's own file always wins.
- **Mistakes grant nothing.** Malformed TOML, wrong types, unknown keys, an unreadable file, a link,
  junction, reparse point or hard link instead of a regular file: all are reported as errors (exit
  code 2), and the project's artifacts are neither removed nor excluded.
- A `.clearcode` file only applies in a detected project root. It does not make a directory a
  project or an artifact. An artifact that contains one is never removed or excluded.

`setup` writes the policy of every project below a directory, including the directory itself and
nested projects. It replaces existing policies, valid or not, without asking:

```text
clearcode setup D:\Data\Projects\source --clean                  # cleanup = true,  exclude_artifacts = true
clearcode setup D:\Data\Projects\Development --keep              # cleanup = false, exclude_artifacts = true
clearcode setup D:\Data\Projects\Development\blentinel --backup  # cleanup = false, exclude_artifacts = false
```

`--keep` is the default. `setup` writes only `.clearcode` files: it removes nothing and runs no
tools. It never writes through a link, or outside the given directory. It reports how many policies
it created, updated, left unchanged or could not write.

## Clean up

Only `clearcode apply` removes anything. It takes four steps:

1. **Allow the projects.** Run `clearcode setup PATH --clean`, or write `cleanup = true` into the
   `.clearcode` of each project yourself. This allows cleanup of those projects but removes
   nothing.

2. **Allow a location.** Put the directory that holds your projects in a configuration file. Without
   this, nothing can be removed.

   ```toml
   # cleanup.toml
   [scan]
   exclude = ["Development/archive"]   # directories that must never be scanned

   [safety]
   allowed_roots = ['D:\Data\Projects']
   ```

3. **Make a plan and review it.** This changes nothing. Artifacts of projects that do not allow
   cleanup are listed separately as retained, and are not in the plan. An empty plan is fine.

   ```text
   clearcode clean D:\Data\Projects --config cleanup.toml --save-plan plan.json
   ```

4. **Apply it.**

   ```text
   clearcode apply plan.json --config cleanup.toml
   ```

**Removal is permanent** and does not use the recycle bin. Later builds may need network access to
download dependencies again.

`apply` removes only directories listed in the plan and never looks for more. Each one is checked
again first, and skipped if it was replaced, is no longer recognized as an artifact, or now contains
something protected. Immediately before removing it, clearcode finds its owning project on disk
again and rereads the `.clearcode` files: if permission was withdrawn, or a policy became
unreadable or invalid, the directory is skipped. A plan never grants permission, and allowing
cleanup later never adds directories to an existing plan. If any candidate is outside the allowed roots, the whole plan is refused.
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

Rclone performs the backup; clearcode only writes the list of directories to leave out.

```powershell
clearcode exclusions D:\Data\Projects --output D:\Data\projects-exclusions.txt
rclone sync "D:\Data\Projects" "X:\Backup\Projects" --exclude-from "D:\Data\projects-exclusions.txt" --dry-run
```

The list contains every detected artifact whose project policies set `exclude_artifacts`, the
default, whether or not they allow cleanup. You don't need to run `setup`, `clean` or `apply`
first. Each line excludes one directory and everything in it, relative to the scan root, with
forward slashes on every platform:

```text
/Development/blentinel/target/**
/source/repos/Example/bin/**
/source/repos/Example/obj/**
```

**Give Rclone the same source directory as the scan root**, or the lines match nothing. Rclone's
pattern characters (`*`, `?`, `[`, `]`, `{`, `}`, `\`) are escaped, so each line matches only the literal
directory. A directory whose name Rclone would read differently, such as one with a line break, is
reported and left in the backup instead of being matched by a broader pattern. Only detected
artifacts are listed: a project's own source is never excluded, and other directories named `bin`
or `obj` are not affected.

The list goes to stdout, and diagnostics go to stderr. If the scan was incomplete, a policy is
invalid or a directory could not be listed exactly, the exit code is 2. The list is still written,
because anything missing from it only stays in the backup. Remember that `rclone sync` deletes
files from the destination; try it with `--dry-run` first.
## What becomes a candidate

A directory needs an owning project *and* evidence of generated content; a name such as `bin` or
`target` is never enough. Near misses are explained by `--verbose`. An artifact is not a candidate
if anything inside it is Git metadata, explicitly excluded, unreadable, or on another filesystem.
Links, junctions and other directory reparse points are never followed.

Some SDK checkouts are recognized by the files their tools write:

- **vcpkg** (`.vcpkg-root`): `downloads`, `buildtrees` and `packages`. `installed` is kept, because
  packages installed in classic mode are not recorded anywhere else. In manifest mode,
  `vcpkg_installed` beside a project's `vcpkg.json` is an artifact.
- **Emscripten SDK** (`emsdk_manifest.json`): `downloads` and every component that `emsdk install`
  marked with `.emsdk_version` (`upstream`, `node/<version>`, `python/<version>`). Your own files in
  the checkout are not touched, and a component built from a Git checkout is protected.
- **CMake builds whose sources are elsewhere** (for example `glfw-3.3.7/build` beside a moved `src`):
  the directory holding the build tree becomes a C/C++ project with the marker
  `build/CMakeCache.txt`, so its `.clearcode` policy decides about the build.

Classification does not guarantee that a directory can be rebuilt; `emsdk install` or `vcpkg install`
has to download everything again. Review the plan, and use `--exclude` or `exclude_artifacts = false`
for anything you want to keep.

Sizes are logical file lengths, and hard links are counted once per entry, so the space actually
used on disk can differ.

## JSON

`--format json` writes `schema_version: 1` to stdout. Warnings and progress go to stderr. `issues`
lists problems; `skipped` lists paths deliberately left out. `complete` is false if anything could
not be read or a policy is invalid, in which case totals are partial. In `scan`, `candidates` are
all detected artifacts. Each has a `cleanup` and a `backup_exclusion` decision with `permitted`
and, if not permitted, a `reason` (`unconfigured`, `disabled`, `invalid-policy` or
`protected-location`) and a `message`. The totals separate detected, cleanup-eligible and
backup-excludable sizes. `projects` entries have a `policy` with its `status` (`unconfigured`,
`configured` or `invalid`), the effective `cleanup` and `exclude_artifacts`, `inherited_from`
and `error`. A reported path that is not valid UTF-8 makes the
report fail instead of being altered.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success, including no candidates |
| 1 | Fatal error, such as an invalid root, configuration or plan, or missing authorization |
| 2 | Partial result: access errors, invalid policies, failed or skipped candidates, policies `setup` could not write, or an incomplete exclusion list; also invalid arguments |

## Configuration

Optional. `--config PATH` is used if given, otherwise `%APPDATA%\clearcode\config.toml` on Windows,
or `$XDG_CONFIG_HOME/clearcode/config.toml` (default `~/.config`) on Linux. Configuration files
inside scanned projects are never loaded; the only file read from a project is its `.clearcode`
policy.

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

`cargo test` runs only tests that remove nothing but their own fixtures. Tests of `apply` and
`setup` are ignored by default and refuse to run outside a disposable environment. Each creates
the `.clearcode` policies its own fixture projects need. **Never run them on a real machine.**
Use these scripts:

```text
scripts/test-linux-isolated.sh        # everything, in a Podman or Docker container
scripts/test-windows-sandbox.ps1      # destructive tests, in Windows Sandbox
```

Dependencies: `clap` (arguments), `rayon` (bounded parallel walk), `serde`, `serde_json` and `toml`
(reports, plans and configuration), `glob` (custom markers), `comfy-table` and `indicatif` (terminal
output), `humantime` (plan times), `tempfile` (atomic file writes and tests), `anyhow` (errors),
`known-folders` and `winapi-util` (Windows system locations and file identity).
