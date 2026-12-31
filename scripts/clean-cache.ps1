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
    for ($path = $full; $path -ne $root; $path = Split-Path -LiteralPath $path) {
        if (-not (Test-Path -LiteralPath $path)) { continue }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Refusing reparse point / symlink: $path"
        }
    }
    return $full
}

$active = @(Get-Process -Name cargo, rustc, citadel-studio -ErrorAction SilentlyContinue)
if ($active.Count -gt 0) {
    $names = ($active | ForEach-Object { "$($_.Name)#$($_.Id)" }) -join ', '
    throw "Active build or studio processes detected ($names); stop them before cleaning caches."
}

# Never delegate deletion to Cargo. CARGO_TARGET_DIR and build.target-dir can
# point outside this checkout. Validate every root before deleting the first.
$paths = @('target\debug')
$preserved = @('target\ngx-sdk', 'assets\baked_dag')
foreach ($profile in 'target\release', 'target\x86_64-pc-windows-msvc\release') {
    $release = Assert-SafeTargetPath $profile
    if (-not (Test-Path -LiteralPath $release -PathType Container)) { continue }
    foreach ($exe in Get-ChildItem -LiteralPath $release -Filter '*.exe' -File) {
        $preserved += Join-Path $profile $exe.Name
    }
    foreach ($cache in 'deps', 'build', 'incremental', '.fingerprint', 'examples') {
        $paths += Join-Path $profile $cache
    }
}
$hadPreserved = @{}
foreach ($rel in $preserved) {
    $hadPreserved[$rel] = Test-Path -LiteralPath (Join-Path $root $rel)
}

if (-not $KeepChecks) {
    $checksRoot = Assert-SafeTargetPath 'target\tmp\checks'
    if (Test-Path -LiteralPath $checksRoot -PathType Container) {
        foreach ($entry in Get-ChildItem -LiteralPath $checksRoot -Force) {
            $paths += Join-Path 'target\tmp\checks' $entry.Name
        }
    }
}
$mode = if ($Apply) { 'APPLY' } else { 'DRY-RUN' }
Write-Host "clean-cache [$mode] | repo: $root"
$targets = foreach ($rel in $paths) {
    $full = Assert-SafeTargetPath $rel
    if (Test-Path -LiteralPath $full) {
        $link = Get-ChildItem -LiteralPath $full -Recurse -Force -Attributes ReparsePoint | Select-Object -First 1
        if ($link) { throw "Refusing nested reparse point: $($link.FullName)" }
        $rel
    }
}
foreach ($rel in $targets) {
    if ($Apply) {
        $full = Assert-SafeTargetPath $rel
        Remove-Item -LiteralPath $full -Recurse -Force
        Write-Host "Removed: $rel"
    } else {
        Write-Host "Would remove: $rel"
    }
}

Write-Host '==> Preserved deliverables check'
foreach ($rel in $preserved) {
    $now = Test-Path -LiteralPath (Join-Path $root $rel)
    if ($hadPreserved[$rel] -and -not $now) {
        throw "Preserved deliverable vanished unexpectedly: $rel"
    }
    Write-Host "  $rel : $now"
}
