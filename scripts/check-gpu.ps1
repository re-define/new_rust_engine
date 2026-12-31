#requires -Version 7.0
# Loaded by check.ps1. Keep all real device workloads serial, including the windows.
function Invoke-StudioCheck {
    param([string]$Label, [string[]]$Arguments, [string]$ExpectedPanel)
    $stdout = Join-Path $reports "$Label.log"
    $stderr = Join-Path $reports "$Label.stderr.log"
    Write-Host "==> citadel-studio $Arguments"
    # Suppress the console only. SW_HIDE also suppresses the first GPUI window
    # and Windows stops delivering the frames that the smoke test must observe.
    $start = [Diagnostics.ProcessStartInfo]::new($studio)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.WorkingDirectory = $PWD.Path
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    $hostProcess = [Diagnostics.Process]::Start($start)
    try {
        $output = $hostProcess.StandardOutput.ReadToEndAsync()
        $errors = $hostProcess.StandardError.ReadToEndAsync()
        $timedOut = -not $hostProcess.WaitForExit(300000)
        if ($timedOut) { $hostProcess.Kill() }
        $hostProcess.WaitForExit()
        $exitCode = $hostProcess.ExitCode
        $output.GetAwaiter().GetResult() | Set-Content -LiteralPath $stdout -Encoding UTF8 -NoNewline
        $errors.GetAwaiter().GetResult() | Set-Content -LiteralPath $stderr -Encoding UTF8 -NoNewline
    } finally {
        $hostProcess.Dispose()
    }
    Get-Content -LiteralPath $stdout, $stderr -Encoding UTF8
    if ($timedOut) { throw "$Label did not exit in five minutes" }
    if ($exitCode -ne 0) { throw "$Label failed (Studio exit $exitCode)" }
    if (-not (Select-String -LiteralPath $stdout -Pattern 'Resource validation .*live: 0, .*submissions: [1-9]\d*, .*faults: 0 ' -Quiet)) {
        throw "$Label did not validate a live GPU workload"
    }
    if ($ExpectedPanel -and -not (Select-String -LiteralPath $stdout -Pattern "Live GPUI\+Vulkan verified .*tab=$ExpectedPanel .*extent=[1-9]\d*x[1-9]\d* .*rdg_passes=[1-9]" -Quiet)) {
        throw "$Label exited before verifying its viewport and panel"
    }
}

function Assert-QualityReport {
    param([string]$Directory, [string]$Scene)
    $report = Get-Content -Raw -LiteralPath (Join-Path $Directory 'quality.json') -Encoding UTF8 | ConvertFrom-Json
    if ($report.passed -isnot [bool] -or -not $report.passed -or $report.scene -cne $Scene -or $report.failures.Count) {
        throw "Invalid quality report for $Scene"
    }
    foreach ($control in 'held_no_jitter', 'held_jitter', 'steady_jitter', 'steady_motion') {
        if ($report.cases.$control.frames -ne $report.limits.samples) { throw "Incomplete $Scene $control" }
    }
    foreach ($entry in $report.cases.PSObject.Properties) {
        $sample = $entry.Value
        if ($sample.per_frame.Count -ne $report.limits.samples -or $sample.evidence.Count -ne 4) {
            throw "Incomplete $Scene evidence for $($entry.Name)"
        }
        foreach ($filename in $sample.evidence) {
            $file = Get-Item -LiteralPath (Join-Path $Directory $filename)
            if ($file.Length -eq 0) { throw "Empty $filename" }
        }
    }
}

# Cargo can select a target triple or a non-default directory.
# Only launch the binary from this successful invocation.
function Build-Studio {
    $log = Join-Path $reports 'release.log'
    Write-Host '==> cargo build --release --locked -p citadel-studio'
    $messages = & cargo build --release --locked -p citadel-studio --message-format=json-render-diagnostics 2> $log
    $code = $LASTEXITCODE
    Get-Content -LiteralPath $log | Write-Host
    if ($code -ne 0) { throw "Studio build failed (cargo exit $code)" }
    $binaries = @(
        foreach ($line in $messages) {
            $item = $line | ConvertFrom-Json
            if ($item.reason -eq 'compiler-artifact' -and $item.target.name -eq 'citadel-studio' -and $item.target.kind -contains 'bin') {
                $item.executable
            }
        }
    )
    if ($binaries.Count -ne 1 -or -not (Test-Path -LiteralPath $binaries[0] -PathType Leaf)) {
        throw 'Expected one citadel-studio executable from Cargo'
    }
    return $binaries[0]
}

function Invoke-GpuChecks {
    $tests = @('test', '--release', '--locked', '-p')
    $serial = @('--', '--ignored', '--test-threads=1')
    $optics = $tests + @('engine-render-core', 'optical_shader_contracts') + $serial
    Invoke-CargoCheck 'optics' $optics @('optical_shader_contracts')
    $required = @(
        'afterlight_daylight_vsm_shades_the_market_and_recovers',
        'meadow_ground_follows_seasons_and_returns_to_summer',
        'parent_culling_preserves_ordered_froxel_lists',
        'startup_and_evaluation_failure_leave_a_complete_native_frame'
    )
    Invoke-CargoCheck 'gpu' ($tests + 'engine-gpu-tests' + $serial) $required
    if ($Dlss) {
        Invoke-CargoCheck 'dlss-clippy' @('clippy', '--locked', '-p', 'engine-gpu-tests', '--features', 'dlss', '--all-targets', '--', '-D', 'warnings')
        $extra = @('ngx_evaluates_both_resolutions_and_resets_on_camera_cuts', 'swapchain_receives_the_full_resolved_image')
        Invoke-CargoCheck 'dlss' ($tests + @('engine-gpu-tests', '--features', 'dlss') + $serial) ($required + $extra)
    }
    $studio = Build-Studio

    foreach ($scene in 'afterlight', 'meadow') {
        $frames = if ($scene -eq 'afterlight') { 40 } else { 60 }
        $tour = @('--scene', $scene, '--validate-resources')
        Invoke-StudioCheck "benchmark-$scene" ($tour + @('--benchmark', $frames, '--check-queues', 'standard'))
        $output = "$reports/$scene"
        Invoke-StudioCheck "quality-$scene" ($tour + @('--quality-gate', $output))
        Assert-QualityReport $output $scene
    }
    Invoke-StudioCheck 'benchmark-vsm' @(
        '--scene', 'afterlight', '--hour', '13.5', '--clouds', 'clear', '--shadows', 'vsm',
        '--validate-resources', '--benchmark', '40', '--check-queues', 'vsm'
    )
    Invoke-StudioCheck 'window' @('--scene', 'afterlight', '--validate-resources', '--ui-frames', '48') 'none'
    Invoke-StudioCheck 'assets' @('--scene', 'meadow', '--validate-resources', '--ui-frames', '60', '--ui-tab', 'assets') 'assets'
}
