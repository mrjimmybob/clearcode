# Clearcode — Revision specification

## 1. Mandatory first implementation step

**Before running any tests, implement the following invariant: Clearcode must never delete an artifact unless a valid, readable `.clearcode` file at the artifact's recognised owning project root explicitly contains `cleanup = true`.**

Implement this check in the actual deletion path, immediately before filesystem removal. Also enforce it when generating a cleanup plan. Do not rely on the saved plan, a parent directory's policy, a command-line flag or global configuration as substitutes for the owning project's explicit permission.

A missing, empty, invalid or unreadable policy file, an omitted cleanup field or `cleanup = false` must not authorise deletion. An existing plan created before this change cannot bypass the check. Preserve all existing deletion safeguards.

Implement this invariant first, before running the existing test suite, smoke tests or test fixtures. All destructive tests must continue to run exclusively in isolated disposable environments using explicit fixture paths (Windows Sandbox or Linux container/VM); never against real user projects. Tests that require deletion must explicitly create an authorising policy in their fixture project.

## 2. Scope

This revision extends the existing Rust implementation for Windows and Linux. It supersedes conflicting requirements in the original specification, particularly executable native cleanup, the old `clean --apply` workflow, project configuration and backup export formats. Retain the current implementation's supported technologies, artifact detection, Git protections, filters, measurement and reporting, unless changed below.

Primary objective: reduce the amount of reproducible development data included in backups. Secondary objective: optionally reclaim local disk space from explicitly selected projects.

Backup exclusion and local cleanup are independent policies.

## 3. Project policy

Use a file named exactly `.clearcode` in the root of each detected project. Its contents are TOML:

```toml
cleanup = false
exclude_artifacts = true
```

Both fields are booleans. The default values are `cleanup = false` and `exclude_artifacts = true`. An empty file is valid. Omitted fields use these defaults.

| Policy state | Cleanup permitted | Exclude detected artifacts from backup |
|---|---|---|
| No file and no inherited backup policy | No | Yes |
| Empty file | No | Yes |
| Explicit cleanup = false | No | According to backup policy |
| Explicit cleanup = true | Yes, subject to all other safeguards | According to backup policy |
| Explicit exclude_artifacts = false | According to cleanup policy | No |
| Invalid or unreadable file | No | No |

Reject malformed TOML, incorrect field types and unknown policy keys; report the affected path and error. Do not silently interpret a malformed policy as permission. A linked or reparse-point policy file must not grant deletion permission.

Apply policies to detected artifacts only. A `.clearcode` file does not create a project, classify arbitrary directories as artifacts, or authorise deleting a project root.

### Nested projects

Use existing project discovery and artifact ownership. A parent policy may supply the backup exclusion setting to projects without their own policy; the nearest applicable valid policy wins. A nested project's own file takes precedence, with omitted fields using the defaults above. An invalid or unreadable policy fails closed for its affected scope rather than inheriting permission.

Cleanup permission is never inherited: each owning project must have its own explicit `cleanup = true`. A parent artifact must not be deleted or excluded as a whole if that would override a protected nested project or its backup policy. If the scanner cannot safely separate the scopes, retain the conflicting artifact.

## 4. Setup command

```text
clearcode setup PATH [--clean | --keep | --backup]
```

The path is required. Accept at most one mode; when no mode is supplied, use `--keep`.

| Mode | cleanup | exclude_artifacts |
|---|---|---|
| --clean | true | true |
| --keep | false | true |
| --backup | false | false |

Examples:

```powershell
clearcode setup D:\Data\Projects\source --clean
clearcode setup D:\Data\Projects\Development --keep
clearcode setup D:\Data\Projects\Development\blentinel --backup
```

Discover projects within the supplied root, including the root itself and nested detected projects. Use the existing discovery rules and explicit scan exclusions. Write one policy file per distinct recognised project root, even if it supports several technologies.

Create or overwrite each regular `.clearcode` file with both fields explicitly set to the chosen mode. Overwrite existing policies, including policies with different values or malformed content. Do not preserve previous settings, prompt for confirmation, or require `--force`. Refuse unsafe writes through links/reparse points or outside the selected root, and report I/O errors.

Setup writes policy files only; it does not delete build data, execute build tools, apply plans or run backups. Report the number of created, updated, unchanged and failed policies. Repeated runs with the same mode are idempotent.

## 5. Existing commands

### scan

Continue identifying and measuring artifacts independently of cleanup permission. Distinguish total detected artifact size, cleanup-eligible size and backup-excludable size. Do not describe retained artifacts as authorised deletions. Account for each directory only once.

### projects

List detected project roots, technologies and effective cleanup and backup exclusion settings. Distinguish unconfigured projects, explicitly configured projects and policy errors. Include policy information in the existing JSON output.

### clean

```text
clearcode clean PATH --save-plan PLAN.json
```

Keep the existing preview and saved-plan workflow. Select only positively identified build artifacts that satisfy the mandatory project policy check and all existing safety rules. Report protected or unconfigured artifacts separately from cleanup candidates. An empty plan is a valid result.

Do not reintroduce `clean --apply`. Native cleanup remains preview-only.

### apply

```text
clearcode apply PLAN.json --config cleanup.toml
```

Retain existing allowed-root authorisation, protected paths, plan validation, candidate identity and link/mount checks, and deletion reporting. The project policy adds a mandatory condition; it does not replace any existing protection.

At apply time, independently resolve/revalidate the actual owning project and candidate against the current filesystem, then reread its local policy before deletion. Never trust a project path or policy value supplied solely by a plan. Skip and report candidates whose permission no longer exists, whose configuration is unreadable or whose scope is no longer valid. Re-enabling a policy must not add candidates to an existing saved plan.

The `--clean` setup mode grants project eligibility only; actual removal still requires an authorised saved plan and explicit apply.

## 6. Backup exclusions

Rclone is the sole backup-tool integration for both Windows and Linux. Clearcode generates exclusions; Rclone performs backups separately. No backup engine or additional tool-specific exporters are required.

```text
clearcode exclusions PATH [--output FILE]
```

Use the same artifact discovery as scan, selecting detected artifacts according to `exclude_artifacts` independently of `cleanup`. Missing or empty policy files default to excluding detected artifacts unless a valid inherited backup policy specifies otherwise. Never exclude the entire project or its source merely because a policy file exists.

Emit an Rclone-compatible UTF-8 exclusion list, one directory-subtree pattern per line. Write to stdout when no output path is supplied; diagnostics go to stderr. Replace the old Robocopy-specific export with the Rclone format.

Example, with scan root `D:\Data\Projects`:

```text
/Development/blentinel/target/**
/Development/m4b/target/**
/source/repos/Example/bin/**
/source/repos/Example/obj/**
```

Patterns must be rooted at the scan root, use forward slashes on both platforms, and correctly escape Rclone pattern metacharacters so only the detected literal paths are matched. Sort and deduplicate entries. Preserve spaces and Unicode. Report paths that cannot be represented faithfully rather than emitting broader patterns. Errors that make policy evaluation or output incomplete must be reported with a nonzero exit status.

The exclusion list is independent of any cleanup plan and can be generated without running setup, clean or apply. Include reproducible .NET bin/obj outputs detected by the existing classifier. Do not globally exclude every directory with those names.

Usage example (preview only):

```powershell
clearcode exclusions D:\Data\Projects --output D:\Data\projects-exclusions.txt
rclone sync "D:\Data\Projects" "X:\Backup\Projects" --exclude-from "D:\Data\projects-exclusions.txt" --dry-run
```

Rclone references: https://rclone.org/filtering/ and https://rclone.org/commands/rclone_sync/. The source passed to Rclone must match the root used to generate the exclusion list. Rclone sync can remove destination files; Clearcode does not invoke it.

## 7. Tests and documentation

After completing the mandatory deletion invariant in section 1, update existing tests and add focused coverage for:

- Missing, empty, malformed, unreadable and explicit true/false policies; omitted fields and incorrect types.
- Apply-time refusal or skip when an authorising policy is removed or changed after planning, including plans generated before this revision.
- Nested projects: explicit owning-root cleanup permission, parent backup inheritance and nested overrides.
- All three setup modes, overwriting existing policies without force or confirmation, repeat runs, nested projects and unchanged build data.
- Independent cleanup and backup decisions, including retained Rust target and excluded .NET bin/obj artifacts.
- Rclone output relative to the selected root, Windows separators, spaces, Unicode and literal pattern metacharacters. Validate filters against disposable fixtures containing similarly named paths.
- Existing filesystem, Git and allowed-root safety regressions.

Keep all destructive tests in the existing isolated test harness. Update README, command help and the repository specification to reflect the revised workflow. Run formatting, lint and the appropriate Windows/Linux test suites only after the mandatory first implementation step is complete.

Do not run setup or apply on the user's actual development directories as part of implementation or testing.
