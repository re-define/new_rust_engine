#requires -Version 7.0
[CmdletBinding()]
param(
    [switch]$Apply,
    [switch]$KeepChecks
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$targetRoot = Join-Path $root 'target'
$targetPrefix = $targetRoot + [IO.Path]::DirectorySeparatorChar

function Assert-SafeTargetPath {
    param([string]$RelativePath)
    $full = [IO.Path]::GetFullPath((Join-Path $root $RelativePath))
    if (-not $full.StartsWith($targetPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing path outside target/: $full"
    }
    if (Test-Path -LiteralPath $full) {
        $item = Get-Item -LiteralPath $full -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Refusing reparse point / symlink: $full"
        }
    }
    return $full
}

$active = @(Get-Process -Name cargo, rustc, citadel-studio -ErrorAction SilentlyContinue)
if ($active.Count -gt 0) {
    $names = ($active | ForEach-Object { "$($_.Name)#$($_.Id)" }) -join ', '
    throw "Active build or studio processes detected ($names); stop them before cleaning caches."
}

$preserved = @(
    'target\ngx-sdk',
    'target\release\citadel-studio.exe',
    'assets\baked_dag'
)
$hadPreserved = @{}
foreach ($rel in $preserved) {
    $hadPreserved[$rel] = Test-Path -LiteralPath (Join-Path $root $rel)
}

$releaseDirs = @(
    'target\release\deps',
    'target\release\build',
    'target\release\incremental',
    'target\release\.fingerprint',
    'target\release\examples'
)

$checkDirs = @()
if (-not $KeepChecks) {
    $checksRoot = Assert-SafeTargetPath 'target\tmp\checks'
    if (Test-Path -LiteralPath $checksRoot -PathType Container) {
        $checkDirs = @(
            Get-ChildItem -LiteralPath $checksRoot -Force |
                ForEach-Object {
                    if ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                        throw "Refusing reparse point under checks: $($_.FullName)"
                    }
                    Join-Path 'target\tmp\checks' $_.Name
                }
        )
    }
}

$mode = if ($Apply) { 'APPLY' } else { 'DRY-RUN' }
Write-Host "clean-cache [$mode] | repo: $root"

Push-Location $root
try {
    $cleanArgs = if ($Apply) { @('clean', '--profile', 'dev') } else { @('clean', '--profile', 'dev', '--dry-run', '--verbose') }
    Write-Host "==> cargo $cleanArgs"
    $cleanOut = & cargo @cleanArgs 2>&1
    if ($LASTEXITCODE -ne 0) {
        $cleanOut | Write-Host
        throw "cargo clean failed (exit $LASTEXITCODE)"
    }
    if ($Apply) {
        $cleanOut | Write-Host
    } else {
        $cleanOut | Select-Object -Last 5 | Write-Host
    }

    foreach ($rel in ($releaseDirs + $checkDirs)) {
        $full = Assert-SafeTargetPath $rel
        if (-not (Test-Path -LiteralPath $full)) { continue }
        if ($Apply) {
            Remove-Item -LiteralPath $full -Recurse -Force
            Write-Host "Removed: $rel"
        } else {
            Write-Host "Would remove: $rel"
        }
    }
} finally {
    Pop-Location
}

Write-Host '==> Preserved deliverables check'
foreach ($rel in $preserved) {
    $now = Test-Path -LiteralPath (Join-Path $root $rel)
    if ($hadPreserved[$rel] -and -not $now) {
        throw "Preserved deliverable vanished unexpectedly: $rel"
    }
    Write-Host "  $rel : $now"
}
