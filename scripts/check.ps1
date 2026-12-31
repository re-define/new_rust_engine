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
    param([string]$Label, [string[]]$Arguments, [string[]]$Expected = @())
    Write-Host "==> cargo $Arguments"
    $log = Join-Path $reports "$Label.log"
    & cargo @Arguments 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath $log
    if ($LASTEXITCODE -ne 0) { throw "$Label failed (cargo exit $LASTEXITCODE)" }
    # An empty libtest filter returns zero. Require the intended tests to actually run.
    foreach ($test in $Expected) {
        $pattern = '^test (?:.*::)?' + [regex]::Escape($test) + ' \.\.\. ok$'
        if (-not (Select-String -LiteralPath $log -Pattern $pattern -Quiet)) {
            throw "$Label did not run $test"
        }
    }
}

function Invoke-ContractChecks {
    foreach ($script in Get-ChildItem -LiteralPath 'scripts', 'games' -Filter '*.ps1' -File -Recurse) {
        $parseErrors = $null
        [void][Management.Automation.Language.Parser]::ParseFile($script.FullName, [ref]$null, [ref]$parseErrors)
        if ($parseErrors.Count) { throw "Invalid PowerShell in $($script.FullName) `n$parseErrors" }
    }
    Invoke-CargoCheck 'boundaries' @('test', '--locked', '-p', 'engine-runtime', '--test', 'module_boundaries') @(
        'feature_packages_do_not_import_their_consumers_or_peers', 'rdg_core_has_zero_vulkan_imports',
        'render_features_and_reconstruction_have_zero_vulkan_leaks'
    )
    Invoke-CargoCheck 'documentation' @('test', '--locked', '-p', 'engine-runtime', '--test', 'documentation') @(
        'manuals_and_layers_match_workspace', 'local_links_and_source_references_resolve',
        'module_manuals_follow_maintenance_guide'
    )
    Invoke-CargoCheck 'hygiene' @('test', '--locked', '-p', 'engine-runtime', '--test', 'repo_hygiene') @(
        'no_forbidden_allow_attributes', 'env_vars_restricted_to_toolchain_allowlist',
        'shader_directory_layout_and_no_orphans', 'test_ignore_and_vulkan_device_isolation',
        'rust_source_file_size_ceiling', 'gate_scripts_pinned_tests_exist'
    )
}

function Invoke-StreamingChecks {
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
    Invoke-CargoCheck 'headless-tests' (@('test') + $headless) @('reference_tours_reject_overrides_in_either_order')
    Invoke-CargoCheck 'native-input' @('test', '--locked', '-p', 'engine-input', '--features', 'native') @(
        'owned_and_standalone_windows_release_hooks_and_route_keyboard_and_mouse'
    )
    Invoke-CargoCheck 'native-audio' @('test', '--locked', '-p', 'engine-audio', '--features', 'native') @(
        'decoded_samples_obey_transport_pause_volume_seek_and_retirement'
        'stream_decodes_off_thread_and_stops_while_game_is_paused'
    )
    # Some non-ignored low-level tests create real Vulkan devices.
    Invoke-CargoCheck 'workspace' @('test', '--locked', '--workspace', '--quiet', '--', '--test-threads=1')
}

Push-Location (Join-Path $PSScriptRoot '..')
try {
    $gpu = $Suite -in @('Gpu', 'All')
    if ($Dlss -and -not $gpu) { throw '-Dlss requires -Suite Gpu or All' }
    $reports = "target/tmp/checks/$ReportName"
    # Never let a previous passing report satisfy a new run.
    New-Item -ItemType Directory -Path $reports | Out-Null
    Write-Host "PowerShell $($PSVersionTable.PSVersion) | $Suite | $reports"
    if ($Suite -eq 'Contracts') {
        Invoke-ContractChecks
        # The workspace suite already runs these unit tests and doctests.
        Invoke-CargoCheck 'movement' @('test', '--locked', '-p', 'engine-uaf')
        $audioCook = 'build_cpu_and_cook_cells_run_without_vulkan'
        Invoke-CargoCheck 'audio-example' @('test', '--locked', '-p', 'engine-sim', '--lib', $audioCook) @($audioCook)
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
    Write-Host "Passed $Suite. Reports: $reports"
} finally {
    Pop-Location
}
