# clearcode — Implementation specification

## 1. Purpose

Build a cross-platform Rust CLI that discovers software projects, identifies reproducible build artifacts and dependency caches, measures their disk usage, and optionally removes them. The same discovery results must be exportable as exclusions for file-based backups, including Windows Robocopy.

The tool must work on a directory containing many unrelated and nested projects, as well as on a single project. Projects may be old, incomplete, uncommitted, or lack Git repositories. Scanning and direct cleanup must not require the corresponding compilers, SDKs or package managers.

Target platforms: Windows and Linux.

Executable and Cargo package name: `clearcode`.

## 2. CLI

Use subcommands and typed arguments, with useful `--help` output. Paths containing spaces and Unicode must work. Resolve a relative path against the current working directory.

```text
clearcode scan [PATH] [OPTIONS]
clearcode projects [PATH] [OPTIONS]
clearcode clean [PATH] [OPTIONS]
clearcode exclusions [PATH] [OPTIONS]
```

PATH defaults to the current working directory. Running without a subcommand displays help.

### Common options

| Option | Behaviour |
|---|---|
| `--config PATH` | Load an explicit TOML configuration file. |
| `--language LANGUAGE` | Restrict project/artifact selection to a technology; repeatable. |
| `--project PATH` | Restrict selection to a detected project at this path, beneath the scan root; repeatable. |
| `--exclude PATH` | Skip a subtree, relative to the scan root or absolute; repeatable. |
| `--jobs N` | Maximum parallel filesystem workers; positive integer. Default: available parallelism. |
| `--no-progress` | Disable transient terminal progress output. |

Use stable language identifiers from section 4. An invalid language or project selection must produce an informative error.

### 2.1 scan

Read-only scan of the requested directory.

```text
clearcode scan D:\Data\Projects
clearcode scan ~/Development --language rust --language dotnet
clearcode scan . --format json
```

Additional options:

- `--format text|json`: default text.
- `--top N`: limit the largest-candidates table; default 20. Does not limit totals or JSON results.
- `--verbose`: include every candidate path, detection evidence and skipped path.

Report project counts by technology, logical file sizes and counts, cleanup candidates, total recoverable bytes and projected size remaining. See section 7.

### 2.2 projects

Discover and list projects with their absolute root paths, technologies and manifest names. Multiple technologies can belong to a single project root.

```text
clearcode projects .
clearcode projects . --language dotnet --format json
```

Support `--format text|json` (default text). This command need not measure individual files and artifact sizes. Use the same discovery and filtering rules as scan.

### 2.3 clean

Without `--apply`, show a cleanup preview with candidate paths, reasons, estimated bytes and totals. No filesystem changes.

```text
clearcode clean .
clearcode clean . --dry-run
clearcode clean . --language rust --apply
clearcode clean . --project ./SomeApp --apply
clearcode clean . --language dotnet --method native --apply
```

Additional options:

- `--dry-run`: explicit preview; mutually exclusive with `--apply`.
- `--apply`: explicitly enable cleanup.
- `--method direct|native`: default direct.
- `--verbose`: detailed per-candidate output.

Direct mode deletes classified directories using Rust filesystem operations. No child processes are required. Native mode invokes supported build-tool cleanup commands, as described in section 6.

An applied cleanup prints successful, failed and skipped operations, plus actual measured reclaimed logical size where determinable. Do not silently fall back from native cleanup to direct deletion.

### 2.4 exclusions

Export the non-overlapping candidate directories selected by the same scanner. This command never deletes anything or runs a backup.

```text
clearcode exclusions D:\Data\Projects --format paths
clearcode exclusions D:\Data\Projects --format json --output exclusions.json
clearcode exclusions D:\Data\Projects --format robocopy --output exclusions.txt
```

Additional options:

- `--format paths|json|robocopy`: default paths.
- `--output PATH`: write the export to a file; otherwise use stdout.

Formats:

- **paths:** one absolute directory path per line, UTF-8, no quoting or commentary.
- **json:** JSON object with schema version, scan root, completeness flag, candidates and issues. Each candidate includes its absolute path, technology, artifact name and reasons.
- **robocopy:** one command-line fragment beginning with `/XD`, followed by individually double-quoted absolute directory paths, e.g. `/XD "D:\Work\App\obj" "D:\Work\Web\node_modules"`. Empty selection produces an empty fragment, not a bare `/XD`. Reject unrepresentable paths rather than emit ambiguous quoting. Intended for Windows Robocopy; do not generate or run the copy command itself.

Robocopy has practical command-line size limits. Warn if the fragment is too long for normal Windows command invocation (use a conservative 8,000 UTF-16 code-unit threshold); still allow the path-list/JSON formats for a caller that splits the backup by independent source subtrees. Never silently truncate, switch to directory-name-wide exclusions or suggest multiple mirror passes on the same destination with different exclusions.

For incomplete scans, return nonzero and do not emit a plain-path or Robocopy fragment that could be mistaken for a complete result. JSON may include partial results with an explicit incomplete flag. For file exports, do not replace an existing output on a failed scan or export; write the successful result via a temporary file in the same directory.

## 3. Discovery and classification

Recursively inspect the scan root for known manifests and project markers, including hidden directories. Do not rely on Git, Git ignore rules, file extensions alone or a global list of directory names.

Use a top-down walk. For each directory:

1. Inspect its immediate entries for manifests and markers.
2. Register all applicable technologies for that project root.
3. Identify child directories satisfying the relevant artifact rules.
4. Prune confirmed artifact subtrees from **project discovery**, but measure them when disk statistics are requested.
5. Continue discovery in other directories to support monorepos, solution trees, workspaces and nested projects.

Candidates are directories, not individual files. A recognized artifact must have evidence connecting it to a known project or generated layout. A directory named `bin`, `target`, `build`, `dist` or `out` alone is not sufficient.

Use normalized absolute paths internally (without following links). Associate each candidate with its owner project, technology and detection reason. Deduplicate identical paths; if selected candidates nest, keep only the outermost candidate for measurement, deletion and exclusion export. Record all applicable reasons for ambiguous multi-technology matches. Apply filters before collapsing overlapping selected candidates. An outer candidate must not cover an explicitly excluded subtree.

Skip Git metadata, symbolic links, junctions and other reparse points as described in section 5. Do not inspect build outputs for project discovery; a dependency's manifest does not turn it into a separate user project.

Discovery and measurement must remain practical on trees with hundreds of thousands of directories and over a million files.

## 4. Built-in language and artifact rules

Implement all of the following technologies in the first version. Use composable detection rules rather than duplicating traversal for each language. The table defines conservative defaults; additional artifact locations can be supplied through TOML.

A standalone manifest is a project marker, not necessarily proof that every conventionally named output directory is disposable. Apply the evidence conditions below. Do not delete arbitrary files based on extensions.

| Identifier | Technology and project markers | Direct cleanup / exclusion candidates |
|---|---|---|
| `dotnet` | `*.csproj`, `*.fsproj`, `*.vbproj`; `*.sln`, `*.slnx` for solution/IDE roots | Project-local `obj` with generated MSBuild/NuGet files; project-local `bin` with recognized .NET configuration/TFM output or generated assemblies and associated runtime/deps files; `TestResults` with generated test reports; solution/project-local `.vs`. |
| `rust` | `Cargo.toml`, including workspace manifests | Root-local `target` with Cargo evidence such as `CACHEDIR.TAG`, `.rustc_info.json`, or standard Cargo profile directories containing `.fingerprint` / `deps` / `incremental`. |
| `javascript` | `package.json` | Project-local or workspace-root `node_modules`; `.turbo` when Turbo configuration or generated cache layout exists. Applies equally to JavaScript and TypeScript. |
| `nextjs` | `package.json` declaring Next.js, or `next.config.*` with adjacent package manifest | `.next` with generated Next.js output/cache markers. |
| `nuxt` | `package.json` declaring Nuxt, or `nuxt.config.*` with adjacent package manifest | `.nuxt`, `.output` with recognized generated Nuxt/Nitro layout. |
| `cpp` | `CMakeLists.txt`, `CMakePresets.json`, `*.vcxproj`, `Makefile` / `makefile` | C/C++ CMake build roots with `CMakeCache.txt` and generated `CMakeFiles`, including recognized `cmake-build-*` directories and build directories named in local presets when statically resolvable; generated `CMakeFiles` inside the project only when accompanied by CMake build markers. Do not infer standalone Make/MSVC output directories from their names. |
| `maven` | `pom.xml` | Project-local `target` with Maven output layout, e.g. `maven-status`, `maven-archiver`, `surefire-reports`, `generated-sources`. |
| `gradle` | `build.gradle`, `build.gradle.kts`, `settings.gradle`, `settings.gradle.kts` | Project-local `.gradle`; `build` with recognizable generated Gradle subdirectories such as `classes`, `tmp`, `generated`, `reports` and `libs` (require multiple output markers or another explicit generated marker). |
| `python` | `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, `Pipfile` | `__pycache__` beneath the project; `.venv` / `venv` with `pyvenv.cfg`; `.pytest_cache`, `.ruff_cache`, `.mypy_cache` within the project. |
| `go` | `go.mod`, `go.work` | Discover and report Go projects. Go typically uses caches outside the project root; do not infer disposable local folders such as `bin` or `vendor`. Custom rules may classify explicitly configured local outputs. |
| `dart` | `pubspec.yaml` | `.dart_tool`; `build` only with generated Dart/Flutter output evidence. |
| `elixir` | `mix.exs` | `_build` with generated Mix environment/output layout; `deps` only with a Mix lockfile and dependency checkout evidence. |
| `haskell` | `stack.yaml`, `cabal.project`, `*.cabal` | `.stack-work`, `dist-newstyle` with recognizable Stack/Cabal generated output layout. |
| `zig` | `build.zig`, `build.zig.zon` | `.zig-cache` / `zig-cache` with Zig cache layout; project-local default `zig-out` with generated install layout (`bin`, `lib`, or `include`). |
| `gleam` | `gleam.toml` | `build` with Gleam-generated package/build metadata and output layout, e.g. `packages` and generated target/environment directories. |

Java projects are detected through Maven and Gradle; JavaScript/TypeScript through package manifests, including framework-specific detection. C and C++ share the `cpp` identifier. Detection of a language without recognized cleanup artifacts is valid and must be reported.

Check manifest contents as data where necessary (e.g. JSON dependencies, CMake preset build paths). Do not execute manifests or project scripts during discovery. Malformed or unreadable manifests that are required for an advanced rule disable that rule and produce an issue rather than broadening matches.

Only consider project-local outputs by default. Custom output directories, environment-specific paths, external caches and unusual build layouts are not inferred by executing tooling. Use custom rules for them within the scan root.

Unrecognized or insufficiently evidenced directories remain untouched. In verbose output, explain skipped ambiguous candidates when a rule almost matches.

## 5. Filesystem safety

These requirements apply to direct cleanup, scans and exclusion exports.

- Validate that the requested root exists and is a directory. Reject a filesystem/volume root as a cleanup root. Resolve the supplied root once; never operate outside it.
- Do not traverse or delete directory symlinks, junctions, mount points crossing into another filesystem/volume, or Windows reparse points. Inspect entries without following links. Include skipped paths in reports. Do not follow file symlinks when measuring.
- Never delete the scan root, a project root, a directory containing a nested project repository, or Git metadata. Protect any `.git` directory or file (including worktree/submodule markers) anywhere in a candidate. If found within a candidate, skip the entire candidate. Do not run Git commands or require Git-tracked-file checks. Do not use `.gitignore` as evidence that deletion is safe.
- Do not delete a candidate containing an explicitly excluded path, inaccessible subtree or a linked/reparse entry that makes recursive deletion unsafe.
- Keep absolute paths and verify component-aware containment; string-prefix comparisons are insufficient.
- Recheck candidate identity, type, evidence and containment immediately before deletion. If changed since scanning, skip and report it. Use link-safe recursive removal; avoid following links encountered during deletion. Handle concurrent filesystem changes as failures or skips rather than claiming success.
- Direct cleanup must not forcibly clear permissions, terminate processes, elevate privileges or take ownership of files. Report access errors, open handles and failed removals.
- No deletion, directory creation, config generation or tool execution during a scan or dry run.
- Direct cleanup is permanent. Print the selected paths and a concise warning that generated artifacts may be needed for later offline builds. The explicit `--apply` flag is the single opt-in; no additional mandatory confirmation dialogs.
- Project and artifact filters apply to deletion, native cleanup selection and exclusion output consistently.

Do not attempt to automatically classify secrets, user assets or source files as disposable. Users may have manually altered generated outputs: the preview exists so they can exclude such directories. The tool does not guarantee every classified artifact is reproducible.

## 6. Native cleanup

Native cleanup is optional, invoked only via `clean --method native --apply`. It can execute build scripts and modify files according to project configuration. Treat it as a trusted-project operation, not a sandbox.

Implement native adapters for common tools:

| Technology | Command (argument array, no shell interpolation) | Working directory |
|---|---|---|
| .NET | `dotnet clean <project-file>` | Project root |
| Rust | `cargo clean --manifest-path <Cargo.toml> --target-dir <validated-local-target>` | Project/workspace root |
| Maven | `mvn clean` | Project root |
| Gradle | `gradle clean` | Project root |
| CMake | `cmake --build <validated-build-dir> --target clean` | Project root |
| Dart/Flutter | `flutter clean` (Flutter projects only) | Project root |
| Zig, Go, JS/TS, Python, Elixir, Haskell, Gleam and other cases without a suitable implemented adapter | Report native cleanup unsupported; use direct mode instead. | — |

Support a native preview showing command and working directory without executing it. Use installed executables from PATH; if absent, report the failure. No implicit downloads, package-manager installs, wrapper execution or shell commands assembled from manifest text. Capture exit code and diagnostic output.

Run one command per appropriate project/build root. Do not invoke native cleanup for a project that has no selected candidate or whose relevant candidate scope includes protected/excluded paths. Resolve an effective local Cargo target directory explicitly; for tools with configured output paths that cannot be safely determined, warn that native commands can exceed the direct-mode candidate scope and skip when known outputs are outside the selected root. Do not claim native commands enforce the discovery/deletion boundary; they can execute project-defined code. Native mode is not used to generate backup exclusions.

Re-scan affected candidates after native operations and report remaining artifacts. A successful native command does not mean all disposable data has been removed. For example, `dotnet clean` may retain directories or outputs for other configurations.

## 7. Measurements and output

### 7.1 Accounting

Use logical file lengths in bytes (not allocated blocks). Regular files only; do not dereference links. Count hard-linked directory entries separately, so the estimate describes the file copy workload rather than guaranteed physical disk savings.

For the selected scan root, report:

- Total logical bytes, regular file count and traversed directory count (excluding skipped subtrees and Git metadata).
- Project root count and counts by technology.
- Candidate count, contained file count and logical bytes.
- Candidate breakdown by technology and artifact type.
- Remaining measured bytes = total measured bytes minus selected candidate bytes.
- Largest candidates, with absolute path, owner, evidence and approximate human-readable size.
- Skipped paths, unreadable entries/errors and scan duration.

Measure each selected artifact subtree exactly once. Make the denominator and scope explicit: language/project filters restrict candidate selection; overall totals remain for the whole scanned root, less explicit exclusions. If measurement is incomplete, report totals as partial and never present unknown bytes as zero-cost certainty.

Use binary units consistently in human-readable output (KiB, MiB, GiB). Use integer bytes and counts in JSON. Assign each candidate one primary technology for additive breakdowns, with all matching technologies separately recorded; prefer the most specific applicable rule and a stable tie-breaking order.

### 7.2 Text output

Formatted terminal tables or aligned columns. Avoid huge default dumps. Show periodic progress on stderr when interactive, and disable animation when output is redirected. Keep final reports on stdout. Errors and warnings go to stderr (and into JSON issue arrays where applicable). Never mix progress with machine-readable output.

Illustrative text output:

```text
Root: D:\Data\Projects
Projects: 184
Scanned: 366.0 GiB | 1,120,420 files

Technology     Candidates    Files       Reclaimable
Rust                   34    280,000       112.0 GiB
.NET                   97    160,000        64.0 GiB
JavaScript             22    310,000        53.0 GiB
...

Total reclaimable: 249.0 GiB
Remaining:         117.0 GiB
Largest candidates:
  24.3 GiB  D:\Data\Projects\rust\example\target  [Cargo output]
...
Scan complete in 18.4s. No files removed.
```

Numbers above are illustrative, not benchmark targets.

### 7.3 JSON

Define serializable Rust structures with a stable `schema_version: 1`. Scan output contains:

```json
{
  "schema_version": 1,
  "root": "/home/user/projects",
  "complete": true,
  "duration_ms": 120,
  "totals": {
    "bytes": 10485760,
    "files": 100,
    "directories": 20,
    "projects": 1,
    "candidate_bytes": 8388608,
    "candidate_files": 80,
    "candidates": 1,
    "remaining_bytes": 2097152
  },
  "projects": [
    {
      "path": "/home/user/projects/app",
      "technologies": ["rust"],
      "markers": ["Cargo.toml"]
    }
  ],
  "candidates": [
    {
      "path": "/home/user/projects/app/target",
      "project": "/home/user/projects/app",
      "technology": "rust",
      "technologies": ["rust"],
      "artifact": "target",
      "reasons": ["Cargo.toml", "target/.rustc_info.json"],
      "bytes": 8388608,
      "files": 80
    }
  ],
  "breakdown": [],
  "issues": []
}
```

The example shows the field shape; populate breakdown entries grouped by technology and artifact with bytes, files and candidate count. Issues have path, category and message. Project and exclusion commands use the applicable subset of this structure with their own totals where appropriate. Sort project and candidate arrays deterministically by path. Preserve native path representations on the filesystem; if a path cannot be represented losslessly in UTF-8, flag it as an issue and fail the corresponding text/JSON export rather than use a destructive lossy path.

### 7.4 Exit codes

- `0`: completed successfully, including zero candidates.
- `1`: fatal error (invalid root, unreadable configuration, output failure, unexpected error).
- `2`: partial operation, filesystem access errors, failed cleanup or incomplete export; CLI parser errors may also use 2.

Explicit exclusions, normal protected metadata and expected link skips are not errors by themselves. Distinguish intentional skips from incomplete measurement caused by access or other unexpected errors. A dry run uses the same eligibility checks as direct cleanup.

## 8. Configuration

Ship built-in rules. No configuration file is needed to run the executable.

Optional TOML configuration discovery:

1. Explicit `--config PATH`, if provided.
2. Conventional platform user configuration: `$XDG_CONFIG_HOME/clearcode/config.toml` or `~/.config/clearcode/config.toml` on Linux; `%APPDATA%/clearcode/config.toml` on Windows.
3. Built-in defaults.

Do not automatically load arbitrary configuration files found inside scanned projects. If an explicitly requested configuration is missing or invalid, return a clear error.

Example:

```toml
[scan]
exclude = ["vendor-experiments", "archives"]
jobs = 8

[rules]
disabled = ["python", "gradle"]

[[custom_rules]]
id = "internal-cmake-output"
language = "cpp"
markers = ["CMakeLists.txt"]
directories = ["build-custom"]
required_entries = ["CMakeCache.txt", "CMakeFiles"]

[[custom_rules]]
id = "go-local-cache"
language = "go"
markers = ["go.mod"]
directories = [".my-build-cache"]
required_entries = []
```

Configuration semantics:

- `scan.exclude`: paths relative to invocation's scan root or absolute; additive with CLI exclusions.
- `scan.jobs`: default worker count; explicit CLI value wins.
- `rules.disabled`: suppress built-in artifact rules for specified technology identifiers without preventing project discovery.
- `custom_rules`: add project-local artifact rules. Unique id; technology identifier from section 4; one or more root-relative marker filenames/globs (any match); one or more literal project-relative directory paths; optional required entries within each candidate (all must exist).
- Reject absolute directory names, parent traversal components and invalid glob syntax in custom rules. Custom rules cannot weaken filesystem or Git metadata protections. A custom rule without required entries represents the user's explicit classification based on its marker and exact path.
- Unknown fields, invalid values and duplicate rule IDs should produce actionable errors.

Use `serde` and `toml`. Document the configuration example and rule semantics in README. Do not require per-project configuration.

## 9. Implementation approach

Use stable Rust and Cargo. Select compatible stable crate versions and commit `Cargo.lock`.

Suggested libraries:

- `clap`: typed CLI.
- `walkdir` or equivalent standard-library traversal: directory enumeration.
- `rayon`: bounded parallel measurement where beneficial.
- `serde`, `serde_json`, `toml`: configuration and reports.
- `comfy-table`, `indicatif`: terminal output and progress.
- `anyhow` or equivalent: contextual errors.
- `tempfile`: isolated test fixtures and safe export staging.

Use Rust platform-specific filesystem metadata where necessary to detect Windows reparse points and filesystem boundaries. Keep dependencies minimal; equivalent libraries are acceptable.

Suggested module separation:

```text
src/
  main.rs          CLI parsing and dispatch
  config.rs        TOML loading and validation
  discovery.rs     project traversal and markers
  rules.rs         built-in and custom artifact classification
  scan.rs          candidate selection and byte/file accounting
  cleanup.rs       direct removal and native adapters
  report.rs        tables, JSON, exclusions
  fs_safety.rs     path validation, links and containment
```

Share discovery, selection and safety code across commands. Keep separate filesystem enumeration and presentation; do not parse human-readable output to implement another command.

Start with a working single-pass discovery and measurement pipeline. Parallelize independent measurements with a bounded worker pool; avoid a thread/task per file or a separate complete filesystem walk for every language. Store aggregate measurements per subtree/project/candidate, not every encountered file. Support cancellation without proceeding to deletion on an incomplete plan.

## 10. Tests and delivery

Include unit and temporary-directory integration tests covering:

- Every built-in technology marker, positive candidate and ambiguous non-candidate.
- Multilanguage roots, nested projects, workspace-level outputs and duplicate/nested candidates.
- Ordinary source directories named `bin`, `target`, `build` and `dist` preserved when evidence is absent.
- Hidden files, custom exclusions and configuration precedence.
- Git metadata, nested repositories, directory links/reparse points, inaccessible paths and changed candidate identity.
- Dry-run makes no changes; applied direct cleanup removes only the expected test artifacts and preserves project manifests/source.
- Byte and count aggregation, empty scans and partial errors.
- Windows/Unix paths, spaces, Unicode and Robocopy quoting/empty/large outputs.
- Native adapter argument generation, preview, missing executable, failed command and remaining-artifact reporting. Use fake test executables or test command construction rather than requiring all compilers/SDKs.

Test Windows and Linux behaviour on the respective platforms when available; document any platform tests not run.

Deliver:

- Compiling Rust project with `Cargo.toml`, `Cargo.lock` and source files.
- Tests runnable with `cargo test`.
- README with installation (`cargo install --path .`), CLI examples, configuration, cleanup limitations and backup export usage.

Run `cargo fmt`, `cargo clippy` and `cargo test` before delivery. Implement scanner/project discovery and reporting first, then direct/native cleanup and exclusion export. The first real dataset should be scanned and previewed before any applied cleanup.
