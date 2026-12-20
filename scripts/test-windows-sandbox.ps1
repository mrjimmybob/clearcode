<#
.SYNOPSIS
Runs the destructive tests in Windows Sandbox.

.DESCRIPTION
Builds the tests on the host without running them, then starts a disposable sandbox without network
access. The sandbox sees one host folder, read-only, that contains only the built programs. Results
are shown in the sandbox window; closing it discards everything.

Windows Sandbox has to be enabled once, from an elevated prompt, followed by a restart:
    Enable-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM -All

.PARAMETER PrepareOnly
Builds the files and the sandbox configuration without starting the sandbox.
#>
param([switch]$PrepareOnly)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$project = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath (Join-Path $project 'Cargo.toml'))) {
    throw "Cannot find the project directory."
}
$staging = Join-Path $project 'target\sandbox'
$programs = Join-Path $staging 'programs'
$null = New-Item -ItemType Directory -Force -Path $programs

# The sandbox has no Visual C++ runtime, so link it statically, in a separate build directory.
$env:RUSTFLAGS = '-C target-feature=+crt-static'
$build = Join-Path $project 'target\sandbox-build'
$messages = & cargo test --no-run --test destructive --message-format json `
    --manifest-path (Join-Path $project 'Cargo.toml') --target-dir $build
if ($LASTEXITCODE -ne 0) { throw 'Building the tests failed.' }
$artifacts = $messages | ConvertFrom-Json |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.executable }
$test = @($artifacts | Where-Object { $_.target.name -eq 'destructive' })
$program = @($artifacts | Where-Object { $_.target.name -eq 'clearcode' })
if ($test.Count -ne 1 -or $program.Count -ne 1) { throw 'Expected one test and one program.' }
Copy-Item -LiteralPath $test[0].executable -Destination (Join-Path $programs 'destructive.exe')
Copy-Item -LiteralPath $program[0].executable -Destination (Join-Path $programs 'clearcode.exe')

# Runs inside the sandbox, as its administrator account.
@'
$ErrorActionPreference = 'Stop'
if ($env:USERNAME -ne 'WDAGUtilityAccount') { throw 'This script only runs in Windows Sandbox.' }
$fixtures = 'C:\clearcode-fixtures'
$null = New-Item -ItemType Directory -Path $fixtures
$env:CLEARCODE_FIXTURES = $fixtures
$env:CLEARCODE_EXE = 'C:\clearcode-programs\clearcode.exe'
& 'C:\clearcode-programs\destructive.exe' --ignored
Write-Host "`nExit code: $LASTEXITCODE (0 means every test passed)"
'@ | Set-Content -LiteralPath (Join-Path $programs 'run.ps1') -Encoding utf8BOM

$hostFolder = [Security.SecurityElement]::Escape($programs)
$configuration = Join-Path $staging 'clearcode.wsb'
@"
<Configuration>
  <Networking>Disable</Networking>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>$hostFolder</HostFolder>
      <SandboxFolder>C:\clearcode-programs</SandboxFolder>
      <ReadOnly>true</ReadOnly>
    </MappedFolder>
  </MappedFolders>
  <LogonCommand>
    <Command>cmd.exe /c start powershell.exe -NoExit -ExecutionPolicy Bypass -File C:\clearcode-programs\run.ps1</Command>
  </LogonCommand>
</Configuration>
"@ | Set-Content -LiteralPath $configuration -Encoding utf8

if ($PrepareOnly) {
    Write-Host "Prepared $configuration"
    return
}
if (-not (Get-Command WindowsSandbox.exe -ErrorAction SilentlyContinue)) {
    throw 'Windows Sandbox is not enabled. See the description of this script.'
}
Start-Process WindowsSandbox.exe -ArgumentList "`"$configuration`""
