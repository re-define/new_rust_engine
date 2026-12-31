#requires -Version 7.0
# Only the fresh self-created export can be used for the destructive fixtures.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Report)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'player-process.ps1')

function Assert-ScratchDirectory {
    $directory = Get-Item -LiteralPath $scratch -Force
    if (-not $directory.PSIsContainer -or $directory.Parent.FullName -ne $temp -or
        $directory.FullName -ne (Join-Path $temp $name) -or
        ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unsafe export directory $scratch"
    }
    foreach ($child in Get-ChildItem -LiteralPath $scratch -Recurse -Force) {
        if ($child.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Unexpected link in export $($child.FullName)"
        }
    }
}

function Test-PackageRejection {
    $tracks = Join-Path $Game 'data/assets/skyway/runner/traversal'
    $mantle = Join-Path $tracks 'mantle.bin'
    $hold = Join-Path $scratch 'hold-mantle.bin'
    Move-Item -LiteralPath $mantle -Destination $hold
    try {
        Invoke-Player 'missing' @('--verify') 'mantle.bin'
    } finally {
        Move-Item -LiteralPath $hold -Destination $mantle
    }
    $slide = Join-Path $tracks 'slide.bin'
    $original = [IO.File]::ReadAllBytes($slide)
    $changed = $original.Clone()
    $changed[-1] = $changed[-1] -bxor 1
    try {
        [IO.File]::WriteAllBytes($slide, $changed)
        Invoke-Player 'corrupt' @('--verify') 'slide.bin'
    } finally {
        [IO.File]::WriteAllBytes($slide, $original)
    }
    Invoke-Player 'restored' @('--verify')
}

function Invoke-Route([string]$Label, [string[]]$Options) {
    $result = Join-Path $Report $Label
    Write-Host "==> exported Skyway $Label"
    & pwsh -NoProfile -NonInteractive -File (Join-Path $PSScriptRoot 'verify.ps1') -Game $Game -Report $result @Options
    if ($LASTEXITCODE -ne 0) { throw "Skyway $Label failed (exit $LASTEXITCODE)" }
    $summary = Get-Content -LiteralPath "$result/summary.json" -Raw | ConvertFrom-Json
    if ($summary.player_sha256 -ne $playerHash -or $summary.package_sha256 -ne $packageHash) {
        throw "Skyway $Label reported a different build"
    }
}

$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '../..')).FullName
$temp = (Get-Item -LiteralPath ([IO.Path]::GetTempPath()) -Force).FullName.TrimEnd('\')
if ($temp -eq $root -or $temp.StartsWith("$root\", [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Game checks require a system temporary directory outside the source tree'
}
$Report = (New-Item -ItemType Directory -Path $Report).FullName
$name = "NewRustEngine-$([guid]::NewGuid().ToString('N'))"
$scratch = (New-Item -ItemType Directory -Path (Join-Path $temp $name)).FullName
try {
    $Game = Join-Path $scratch 'SkywayRelay'
    $cache = Join-Path $Report 'cache'
    & pwsh -NoProfile -NonInteractive -File (Join-Path $root 'scripts/export-game.ps1') -Project (Join-Path $PSScriptRoot 'game.json') -Assets (Join-Path $root 'assets') -Destination $Game 2>&1 |
        ForEach-Object { "$_" } | Tee-Object -FilePath (Join-Path $Report 'export.log')
    if ($LASTEXITCODE -ne 0) { throw "Skyway export failed (exit $LASTEXITCODE)" }
    Assert-ScratchDirectory
    $exe = (Get-Item -LiteralPath (Join-Path $Game 'SkywayRelay.exe')).FullName
    $playerHash = (Get-FileHash -LiteralPath $exe).Hash
    $packageHash = (Get-FileHash -LiteralPath "$Game/package.json").Hash
    Test-PackageRejection
    $trace = Join-Path $Report 'detached'
    Invoke-Player 'detached' @('--frames','4','--validate','--no-cache','--report',$trace) -CloseStdout
    $stats = Get-Content -LiteralPath "$trace/validation.json" -Raw | ConvertFrom-Json
    if ($stats.submissions -ne 4 -or $stats.checked_references -le 0 -or
        $stats.live -ne 0 -or $stats.faults -ne 0 -or $stats.created -ne $stats.destroyed) {
        throw 'Lost resource checks after the output pipe was closed'
    }
    Invoke-Route 'main-validation' @('-Validate', '-Cache', $cache)
    Invoke-Route 'traversal-validation' @('-Traversal', '-Validate', '-Cache', $cache)
    Invoke-Route 'main-capture' @('-NoCache', '-Capture')
    Invoke-Route 'traversal-capture' @('-Traversal', '-Capture', '-Cache', $cache)
} finally {
    Assert-ScratchDirectory
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
