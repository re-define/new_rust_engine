#requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Contracts', 'Workspace', 'Streaming', 'Gpu', 'Game', 'All')]
    [string]$Suite = 'Workspace',
    [switch]$Dlss,
    [ValidatePattern('^[A-Za-z0-9_-]+$')]
    [string]$ReportName = (Get-Date -Format 'yyyyMMdd-HHmmss-fff')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Invoke-CargoCheck {
    param([string]$Label, [string[]]$Arguments)
    Write-Host "==> cargo $Arguments"
    $log = Join-Path $reports "$Label.log"
    & cargo @Arguments 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath $log
    if ($LASTEXITCODE -ne 0) { throw "$Label failed (cargo exit $LASTEXITCODE)" }
    if ($Arguments[0] -eq 'test') { Confirm-TestResult $plan $Label $log }
}

function Invoke-ContractChecks {
    foreach ($script in Get-ChildItem -LiteralPath 'scripts', 'games' -Filter '*.ps1' -File -Recurse) {
        $parseErrors = $null
        [void][Management.Automation.Language.Parser]::ParseFile($script.FullName, [ref]$null, [ref]$parseErrors)
        if ($parseErrors.Count) { throw "Invalid PowerShell in $($script.FullName) `n$parseErrors" }
    }
    $tests = @('test', '--locked', '-p', 'engine-runtime', '--test')
    Invoke-CargoCheck 'boundaries' ($tests + 'module_boundaries')
    Invoke-CargoCheck 'documentation' ($tests + 'documentation')
    Invoke-CargoCheck 'hygiene' ($tests + 'repo_hygiene')
}

function Invoke-StreamingChecks {
    Invoke-CargoCheck 'query' @('run', '--locked', '--release', '-p', 'engine-world', '--example', 'query_bench', '--', '100000', '240')
    Invoke-CargoCheck 'projection' @('run', '--locked', '--release', '-p', 'engine-sim', '--example', 'projection_bench', '--', 'lights')
    foreach ($profile in 'mesh', 'linked') {
        Invoke-CargoCheck "partition-$profile" @('run', '--locked', '--release', '-p', 'engine-world', '--example', 'partition_bench', '--', '100000', '4', 'wcell', $profile)
    }
    foreach ($pattern in 'grouped', 'interleaved', 'disjoint') {
        Invoke-CargoCheck "migration-$pattern" @('run', '--locked', '--release', '-p', 'engine-world', '--example', 'migration_bench', '--', '240', $pattern)
    }
}

function Invoke-WorkspaceChecks {
    Invoke-CargoCheck 'fmt' @('fmt', '--all', '--', '--check')
    Invoke-CargoCheck 'clippy' @('clippy', '--locked', '--workspace', '--all-targets', '--', '-D', 'warnings')
    Invoke-ContractChecks
    $headless = @('--locked', '-p', 'citadel-studio', '--no-default-features')
    Invoke-CargoCheck 'headless-clippy' (@('clippy') + $headless + @('--all-targets', '--', '-D', 'warnings'))
    Invoke-CargoCheck 'headless-tests' (@('test') + $headless)
    foreach ($module in 'input','audio') {
        Invoke-CargoCheck "native-$module" @('test', '--locked', '-p', "engine-$module", '--features', 'native')
    }
    # Some non-ignored low-level tests create real Vulkan devices.
    Invoke-CargoCheck 'workspace' @('test', '--locked', '--workspace', '--quiet', '--', '--test-threads=1')
}

Push-Location (Join-Path $PSScriptRoot '..')
try {
    $gpu = $Suite -in @('Gpu', 'All')
    if ($Dlss -and -not $gpu) { throw '-Dlss requires -Suite Gpu or All' }
    . (Join-Path $PSScriptRoot 'test-gates.ps1')
    $groups = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'required-tests.json') -Raw | ConvertFrom-Json
    $plan = New-TestPlan $Suite $Dlss.IsPresent $groups
    $reports = "target/tmp/checks/$ReportName"
    # Never let a previous passing report satisfy a new run.
    New-Item -ItemType Directory -Path $reports | Out-Null
    Write-Host "PowerShell $($PSVersionTable.PSVersion) | $Suite | $reports"
    if ($Suite -eq 'Contracts') {
        Invoke-ContractChecks
        # The workspace suite already runs these unit tests and doctests.
        Invoke-CargoCheck 'movement' @('test', '--locked', '-p', 'engine-uaf')
        Invoke-CargoCheck 'audio-example' @('test', '--locked', '-p', 'engine-sim', '--lib', $plan['audio-example'][0])
        Invoke-CargoCheck 'examples' @('test', '--locked', '-p', 'engine-hud', '-p', 'engine-sim', '--doc')
    }
    if ($Suite -in @('Workspace', 'All')) { Invoke-WorkspaceChecks }
    if ($Suite -in @('Streaming', 'All')) { Invoke-StreamingChecks }
    if ($gpu) {
        . (Join-Path $PSScriptRoot 'check-gpu.ps1')
        Invoke-GpuChecks
    }
    if ($Suite -in @('Game', 'All')) {
        & (Join-Path $PSScriptRoot '../games/skyway/check-export.ps1') -Report (Join-Path $reports 'game')
    }
    Assert-TestPlanComplete $plan
    Write-Host "Passed $Suite. Reports: $reports"
} finally {
    Pop-Location
}
