# Windows installer: build + install update-agents, install the bundled
# catalogue, create launchers, and register daily scheduled runs at
# 10:00, 12:00, 15:00, and 18:00.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $Cargo) {
    $CargoBin = Join-Path $HOME '.cargo\bin'
    $CargoExe = Join-Path $CargoBin 'cargo.exe'
    if (Test-Path -LiteralPath $CargoExe) {
        $Cargo = Get-Command $CargoExe
    }
}
if (-not $Cargo) {
    throw 'cargo not found; install Rust or put ~/.cargo/bin on PATH'
}

if ($env:CARGO_HOME -and -not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
    $CargoHome = [IO.Path]::GetFullPath($env:CARGO_HOME)
} else {
    $CargoHome = Join-Path $HOME '.cargo'
}
$CargoBinDir = Join-Path $CargoHome 'bin'
$Canonical = Join-Path $CargoBinDir 'update-agents.exe'
$LocalBin = Join-Path $HOME '.local\bin'
$AgentDataHome = if ($env:XDG_DATA_HOME -and [IO.Path]::IsPathRooted($env:XDG_DATA_HOME)) {
    $env:XDG_DATA_HOME
} else {
    Join-Path $HOME '.local\share'
}
$AgentsDir = Join-Path $AgentDataHome 'update-agents\agents.d'

Push-Location $RepoRoot
try {
    & $Cargo.Source install --locked --path .
    if ($LASTEXITCODE -ne 0) {
        throw "cargo install failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

if (-not (Test-Path -LiteralPath $Canonical -PathType Leaf)) {
    throw "cargo install did not produce $Canonical"
}
New-Item -ItemType Directory -Force -Path $LocalBin | Out-Null

# Keep one canonical binary; a lightweight shim on PATH can follow self-update.
$Shim = Join-Path $LocalBin 'update-agents.cmd'
$ShimBody = "@echo off`r`n`"$Canonical`" %*`r`n"
Set-Content -LiteralPath $Shim -Value $ShimBody -Encoding ASCII -NoNewline

# Install the program-owned catalogue; optional user descriptors stay in
# %XDG_CONFIG_HOME%\update-agents\agents.d or ~\.config\update-agents\agents.d.
$SourceAgents = Join-Path $RepoRoot 'agents.d'
$SourcePattern = Join-Path $SourceAgents '*.json'
New-Item -ItemType Directory -Force -Path $AgentsDir | Out-Null
if (Test-Path -LiteralPath $AgentsDir) {
    Get-ChildItem -LiteralPath $AgentsDir -Filter '*.json' -File -ErrorAction SilentlyContinue |
        Remove-Item -Force
}
Copy-Item -Path $SourcePattern -Destination $AgentsDir -Force

# Scheduled runner: scheduled tasks need explicit PATH entries for version
# managers and package managers that are normally added by a login shell.
$ScheduleCmd = Join-Path $LocalBin 'update-agents-scheduled.cmd'
$ScheduleCmdBody = @"
@echo off
set PATH=$LocalBin;$CargoBinDir;%PATH%
`"$Canonical`" --quiet --if-idle
"@
Set-Content -LiteralPath $ScheduleCmd -Value $ScheduleCmdBody -Encoding ASCII -NoNewline

$ScheduleTimes = @('10:00', '12:00', '15:00', '18:00')
foreach ($time in $ScheduleTimes) {
    $taskName = "update-agents-$($time.Replace(':', ''))"
    $taskRun = "`"$ScheduleCmd`""
    & schtasks /Create /F /SC DAILY /ST $time /TN $taskName /TR $taskRun
    if ($LASTEXITCODE -ne 0) {
        throw "schtasks /Create failed for $time with exit code $LASTEXITCODE"
    }
}

Write-Host "binary:    $Canonical"
Write-Host "shim:      $Shim -> $Canonical"
Write-Host "catalogue: $AgentsDir"
Write-Host "cron:      daily runs at 10:00, 12:00, 15:00, 18:00 (schtasks)"
Write-Host "verify:    schtasks /Query /TN update-agents-1000"
