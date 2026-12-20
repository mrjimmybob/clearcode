# clearcode — Implementation specification

## 1. Purpose

Build a cross-platform Rust CLI that discovers software projects, identifies reproducible build artifacts and dependency caches, measures their disk usage, and optionally removes them through a reviewed, saved plan. The same discovery results must be exportable as exclusions for file-based backups, including Windows Robocopy.

The tool must work on a directory containing many unrelated and nested projects, as well as on a single project. Projects may be old, incomplete, uncommitted, or lack Git repositories. Scanning and direct cleanup must not require the corresponding compilers, SDKs or package managers.

Target platforms: Windows and Linux.

Executable and Cargo package name: `clearcode`.

## 2. CLI

Use subcommands and typed arguments, with useful `--help` output. Paths containing spaces and Unicode must work. Resolve a relative path against the current working directory.

```text
clearcode scan [PATH] [OPTIONS]
clearcode projects [PATH] [OPTIONS]
clearcode clean [PATH] [OPTIONS]
clearcode apply FILE [OPTIONS]
clearcode exclusions [PATH] [OPTIONS]
```

PATH defaults to the current working directory. Running without a subcommand displays help.

### Common options

These apply to `scan`, `projects`, `clean` and `exclusions`.

| Option | Behaviour |
|---|---|
| `--config PATH` | Load an explicit TOML configuration file. |
| `--language LANGUAGE` | Restrict project/artifact selection to a technology; repeatable. |
| `--project PATH` | Restrict selection to the detected project at this path, beneath the scan root, and all projects nested below it; repeatable. Selecting a .NET solution therefore includes its constituent projects in subdirectories. Resolved against the working directory, then against the scan root. |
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

Preview cleanup, with candidate paths, reasons, estimated bytes and totals. This command never removes anything and has no option to do so.

```text
clearcode clean .
clearcode clean . --language rust --save-plan plan.json
clearcode clean . --method native
```

Additional options:

- `--save-plan FILE`: save exactly the previewed candidates as a JSON cleanup plan (section 2.4). Write it atomically and replace an existing file only if that is a cleanup plan. Refuse to save when an explicit exclusion matches nothing, because a mistyped exclusion must not lead to removing what it was meant to protect.
- `--method direct|native`: default direct. Native is preview only (section 6) and cannot be saved as a plan.
- `--verbose`: detailed per-candidate output and skipped paths.

Candidates in protected locations (section 5.2) are listed as skipped and never enter a plan. Say when the current configuration would not permit applying the plan.

### 2.4 apply

Execute a saved cleanup plan. This is the only destructive command.

```text
clearcode apply plan.json --config cleanup.toml
```

Options: `--config PATH`, `--jobs N`, `--verbose`.

A plan is JSON with `kind: "clearcode-cleanup-plan"`, `schema_version`, `generated_at` (RFC 3339, UTC), the absolute scan `root`, the scan's `complete` flag, absolute `exclusions`, and `candidates`. Each candidate has its absolute `path`, owning `project`, `technology`, `artifact`, detection `reasons`, filesystem `identity` (volume, file number and creation time where recorded), `bytes` and `files`.

Order of operations:

1. Load the configuration and validate all allowed roots (section 5.1).
2. Validate the plan. It is untrusted input and grants no permission. Reject unknown fields, unsupported versions, paths that are not normalized absolute paths, candidates outside the scan root or their project, and overlapping candidates.
3. Check every candidate against the protected locations and allowed roots. If one fails, refuse the whole plan and remove nothing.
4. Print the plan. Then, for each candidate, verify it again (section 5.3) and remove it directly.

Never discover additional candidates. Artifacts created after planning are ignored.

Print successful, failed and skipped candidates and the measured reclaimed logical size where determinable. A plan can be applied again: candidates that no longer exist are reported as already gone.

### 2.5 exclusions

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

For incomplete scans, return nonzero and do not emit a plain-path or Robocopy fragment that could be mistaken for a complete result. JSON on stdout may include partial results with an explicit incomplete flag; no format writes a file from an incomplete scan. For file exports, do not replace an existing output on a failed scan or export; write the successful result via a temporary file in the same directory.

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

Only consider project-local outputs by default. Custom output directories, environment-specific paths, external caches and unusual build layouts are not inferred by executing tooling. Use custom rules for them within the scan root. Copies of third-party source code count as projects like any other. Protect installed toolchains such as emsdk with configured exclusions; do not hardcode them.

Unrecognized or insufficiently evidenced directories remain untouched, including empty ones. In verbose output, explain skipped ambiguous candidates when a rule almost matches.

## 5. Filesystem safety

Read-only commands are not restricted to particular locations. Destructive operations need both of the following, which are independent of each other, and then verification of every candidate.

### 5.1 Allowed roots

Destructive operations require a configuration that lists the permitted roots:

```toml
[safety]
allowed_roots = []
```

- An empty or absent list disables destructive operations. There is no command-line override and no built-in path.
- Any number of roots may be listed. They must be absolute paths without parent traversal.
- Resolve and validate all of them before any destructive operation. A root that is missing, not a directory, or that is, contains or lies inside a protected location is an error that disables the whole operation.
- Every candidate must be strictly inside an allowed root. Never delete the allowed root itself.

### 5.2 Protected locations

Regardless of the allowed roots, reject cleanup of:

- Filesystem and volume roots.
- User home directories and their ancestors.
- Windows system directories.
- Program Files directories.
- AppData and equivalent application installation or data locations: ProgramData, Windows Apps, XDG directories, standard Unix system directories, and hidden directories directly inside a home directory.
- Git metadata.

Determine these from the operating system at run time. Environment variables may add protected locations but not remove any. Recognize AppData, Program Files and similar names on any volume, so that foreign or mounted Windows volumes are covered. If home directories cannot be determined, refuse.

Development directories inside a home directory are eligible when an allowed root lists them explicitly and they are outside the locations above.

Prevent bypasses through symbolic links, junctions, mount points, path aliases and parent traversal: compare resolved paths by component, require the candidate's resolved path to equal its planned path and to be on the volume of its allowed root, and reject mounts between the allowed root and the candidate or inside the candidate, including Linux bind mounts.

### 5.3 Scanning and removal

- Validate that the requested root exists and is a directory. Resolve the supplied root once; never operate outside it.
- Do not traverse directory symlinks, junctions, mount points crossing into another filesystem/volume, or Windows reparse points. Inspect entries without following links. Include skipped paths in reports. Do not follow file symlinks when measuring.
- Symbolic links and junctions inside a confirmed artifact may be removed with it. Remove the link itself; never follow it or modify its target. A candidate that contains a mount point or a reparse point of unknown type is skipped.
- Never delete the scan root, a project root, a directory containing a nested project repository, or Git metadata. Protect any `.git` directory or file (including worktree/submodule markers) anywhere in a candidate. If found within a candidate, skip the entire candidate. Do not run Git commands or require Git-tracked-file checks. Do not use `.gitignore` as evidence that deletion is safe.
- Do not delete a candidate containing an explicitly excluded path or an inaccessible subtree.
- Keep absolute paths and verify component-aware containment; string-prefix comparisons are insufficient.
- Immediately before deletion, recheck candidate identity, type, owner, evidence, contents and containment with the same rules as the scan. If changed since planning, skip and report it. A changed size alone is not a reason to skip. Use link-safe recursive removal. Handle concurrent filesystem changes as failures or skips rather than claiming success.
- Remove a candidate's top-level files last, so that a partially removed artifact is still recognized and can be finished later.
- Direct cleanup must not change permissions, terminate processes, elevate privileges or take ownership of files. Report access errors, open handles and failed removals.
- No deletion, directory creation, config generation or tool execution during a scan or preview. The only files written are those named by `--output` and `--save-plan`.
- Direct cleanup is permanent. Print the selected paths and a concise warning that generated artifacts may be needed for later offline builds. Applying a saved plan under a configuration that allows its location is the opt-in; no additional confirmation dialogs.
- Project and artifact filters apply to cleanup plans, native previews and exclusion output consistently.

Do not attempt to automatically classify secrets, user assets or source files as disposable. Users may have manually altered generated outputs: the preview exists so they can exclude such directories. The tool does not guarantee every classified artifact is reproducible.

## 6. Native cleanup

**Execution is disabled.** Build tools can run project-defined scripts and operate outside the validated candidate paths, which section 5 cannot prevent. Until commands can be isolated, `clean --method native` only shows what would run, and no command line option executes it. The implementation is retained and described below; enabling it is a separate decision.

Native cleanup can execute build scripts and modify files according to project configuration. Treat it as a trusted-project operation, not a sandbox.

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

Support a native preview showing command and working directory without executing it. On execution, use installed executables from PATH; if absent, report the failure. No implicit downloads, package-manager installs, wrapper execution or shell commands assembled from manifest text. Capture exit code and diagnostic output.

Run one command per appropriate project/build root. Do not invoke native cleanup for a project that has no selected candidate or whose relevant candidate scope includes protected/excluded paths. Resolve an effective local Cargo target directory explicitly; for tools with configured output paths that cannot be safely determined, warn that native commands can exceed the direct-mode candidate scope and skip when known outputs are outside the selected root. Skip CMake build directories whose cache was generated for another location, because their clean target would act there. Do not claim native commands enforce the discovery/deletion boundary; they can execute project-defined code. Native mode is not used to generate backup exclusions.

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
  "issues": [],
  "skipped": []
}
```

The example shows the field shape; populate breakdown entries grouped by technology and artifact with bytes, files and candidate count. Issues have path, category and message. `skipped` has the same shape and lists paths that were intentionally left out, such as links, Git metadata, exclusions, protected artifacts and near misses, so that they are not confused with errors. `projects_by_technology` maps identifiers to project counts. Project and exclusion commands use the applicable subset of this structure with their own totals where appropriate. Sort project and candidate arrays deterministically by path. Preserve native path representations on the filesystem; if a path cannot be represented losslessly in UTF-8, flag it as an issue and fail the corresponding text/JSON export rather than use a destructive lossy path.

### 7.4 Exit codes

- `0`: completed successfully, including zero candidates.
- `1`: fatal error (invalid root, unreadable configuration, output failure, missing authorization, invalid or refused plan, unexpected error).
- `2`: partial operation, filesystem access errors, failed or skipped candidates when applying a plan, or incomplete export; CLI parser errors may also use 2.

Explicit exclusions, normal protected metadata and expected link skips are not errors by themselves. Distinguish intentional skips from incomplete measurement caused by access or other unexpected errors. A preview uses the same eligibility checks as direct cleanup.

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

[safety]
allowed_roots = []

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
- `safety.allowed_roots`: directories below which `apply` may remove artifacts (section 5.1). Literal absolute paths; no variables or `~`.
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
  plan.rs          saved cleanup plans
  authorization.rs allowed roots and protected locations
  cleanup.rs       direct removal
  native.rs        native adapters (preview only)
  exclusions.rs    backup exclusion formats
  report.rs        tables, JSON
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
- Previews make no changes; applying a plan removes only the planned test artifacts and preserves project manifests/source.
- Missing configuration, allowed-root validation, protected locations, invalid and edited plans, altered candidates, and escapes through links, junctions and mounts.
- A cleanup started by mistake in a home directory, which must be harmless.
- Byte and count aggregation, empty scans and partial errors.
- Windows/Unix paths, spaces, Unicode and Robocopy quoting/empty/large outputs.
- Native adapter argument generation, preview, missing executable, failed command and remaining-artifact reporting. Use fake test executables or test command construction rather than requiring all compilers/SDKs.

### 10.1 Destructive tests

Tests that remove files run only in a disposable environment without writable access to the host's personal directories or projects: a container or VM for Linux; Windows Sandbox or a disposable VM for Windows. Never run them on a live host, not even against temporary or development directories.

- They are ignored by default and panic before creating anything unless such an environment is detected.
- Each test creates its own temporary directory, projects and configuration. The configuration allows only that directory and is passed explicitly. Tests never inherit the user's configuration.
- They use the production executable, which has no test mode or bypass.
- Scripts use explicit absolute paths and stop at once if creating or validating a fixture fails.

`scripts/test-linux-isolated.sh` and `scripts/test-windows-sandbox.ps1` implement this.

### 10.2 Delivery

Test Windows and Linux behaviour on the respective platforms when available; document any platform tests not run.

Deliver:

- Compiling Rust project with `Cargo.toml`, `Cargo.lock` and source files.
- Tests runnable with `cargo test`, which runs only non-destructive tests.
- README with installation (`cargo install --path .`), CLI examples, configuration, cleanup limitations and backup export usage.

Run `cargo fmt`, `cargo clippy` and `cargo test` before delivery. Implement scanner/project discovery and reporting first, then direct/native cleanup and exclusion export. Use real datasets only for scanning, previews and planning. Only the user authorizes and applies cleanup of real projects.
