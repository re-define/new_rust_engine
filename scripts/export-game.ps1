#requires -Version 7.0
<#
Build only the selected player, using the static MSVC runtime. Cargo's
artifact record determines its actual path, including custom target roots.
The executable owns validation, cooking and atomic directory publication.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Project,
    [Parameter(Mandatory)][string]$Destination,
    [string]$Assets,
    [string]$CargoManifest,
    [switch]$Offline
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'Windows x64 export requires a Windows build machine' }
$Project = (Get-Item -LiteralPath $Project).FullName
$projectDir = Split-Path -LiteralPath $Project
if (-not $CargoManifest) { $CargoManifest = Join-Path $projectDir 'player/Cargo.toml' }
$CargoManifest = (Get-Item -LiteralPath $CargoManifest).FullName
$engine = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
if (Test-Path -LiteralPath $Destination) { throw "Choose a new export directory $Destination" }
if ($Assets) { $Assets = (Get-Item -LiteralPath $Assets).FullName }
$manifest = Get-Content -Raw -LiteralPath $Project | ConvertFrom-Json -AsHashtable
$player = $manifest.export.package
if ($manifest.version -ne 1 -or $manifest.export.target -cne 'windows-x86_64' -or $player -cnotmatch '^player-[a-z0-9-]+$') {
    throw 'Expected a v1 game manifest naming a Windows x64 player package'
}

function Invoke-BuiltGame([string]$File, [string[]]$Options) {
    # A pipeline waits for a Windows GUI executable and forwards diagnostics.
    & $File @Options | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Player returned $LASTEXITCODE" }
}

$triple = 'x86_64-pc-windows-msvc'
Push-Location -LiteralPath (Split-Path -LiteralPath $CargoManifest)
try {
    $flags = @('-Ctarget-feature=+crt-static', "--remap-path-prefix=$engine=.", "--remap-path-prefix=$HOME=home")
    if (-not $projectDir.StartsWith("$engine\", [StringComparison]::OrdinalIgnoreCase)) {
        $flags += "--remap-path-prefix=$projectDir=project"
    }
    $config = "target.$triple.rustflags=" + (ConvertTo-Json $flags -Compress)
    $build = @('build','--release','--locked','--manifest-path',$CargoManifest,'--target',$triple,'--config',$config,'--package',$player,'--bin',$player,'--message-format=json-render-diagnostics')
    if ($Offline) { $build += '--offline' }
    $artifacts = @(cargo @build | ForEach-Object {
        $record = ConvertFrom-Json -InputObject $_ -AsHashtable
        if ($record.reason -eq 'compiler-artifact' -and $record.target.name -eq $player -and $record.executable) {
            $record.executable
        }
    })
    if ($LASTEXITCODE -ne 0 -or $artifacts.Count -ne 1) { throw "Failed to build $player" }
    $options = @('--project',$Project,'--export',$Destination)
    if ($Assets) { $options += @('--assets',$Assets) }
    Invoke-BuiltGame $artifacts[0] $options
    $installed = Join-Path $Destination $manifest.export.executable
    Invoke-BuiltGame $installed @('--verify')
    Write-Host "Ready $installed"
} finally {
    Pop-Location
}
