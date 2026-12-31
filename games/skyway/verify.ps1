#requires -Version 7.0
<#
Run the exported Windows game. Input is deliberately injected at the logical
event boundary. This exercises the real window and renderer, not a hardware
keyboard or controller. Keep GPU validation, timestamps and throughput separate.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Game,
    [Parameter(Mandatory)][string]$Report,
    [ValidateSet('hybrid','vsm','screen','hardware')][string]$Profile = 'hybrid',
    [ValidateSet('auto','khr-tlas','khr')][string]$RayBackend = 'auto',
    [string]$Cache,
    [switch]$NoCache,
    [ValidateRange(0,240)][int]$GpuStride = 0,
    [switch]$Validate,
    [switch]$Traversal,
    [switch]$Capture
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-Condition([bool]$Passed, [string]$Reason) {
    if (-not $Passed) { throw $Reason }
}

function Invoke-Player([string]$Name, [string[]]$Options) {
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $exe
    $info.WorkingDirectory = $Game
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = $info.StandardErrorEncoding = [Text.Encoding]::UTF8
    if ($Options -contains '--verify') { $info.WindowStyle = 'Hidden' }
    $info.Environment.Clear()
    foreach ($key in 'SystemRoot','WINDIR','LOCALAPPDATA','USERPROFILE','TEMP','TMP','APPDATA','PROGRAMDATA','COMSPEC','SystemDrive','ProgramFiles') {
        $info.Environment[$key] = [Environment]::GetEnvironmentVariable($key)
    }
    $info.Environment['PATH'] = "$env:WINDIR\System32;$env:WINDIR"
    foreach ($option in $Options) { $info.ArgumentList.Add($option) }
    $process = [Diagnostics.Process]::Start($info)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        $log = Join-Path $Report "$Name.log"
        Set-Content -LiteralPath $log -Value ($stdout.Result + $stderr.Result) -Encoding utf8
        Assert-Condition ($process.ExitCode -eq 0) "$Name returned $($process.ExitCode). See $log"
    } finally {
        $process.Dispose()
    }
}

function Assert-RenderSample($rt, $i) {
    $g = $rt.geometry
    $l = $rt.lighting
    Assert-Condition ($rt.overflow -eq 0 -and -not $rt.shadow_retry -and ($rt.shadow_drops -join '') -eq '0000' -and $l.rays[2] -eq 0) "GPU queue overflow at $i"
    Assert-Condition ($g.dag_misses -eq 0 -and $g.resident -le $g.capacity -and $g.roots -le $g.root_capacity -and $g.tiles -le $g.tile_capacity) "Missing cook or over budget at $i"
    Assert-Condition (($g.probes_failed -join '') -eq '00' -and $g.pages -gt 0) "Missing geometry feedback at $i"
}

function Test-RunnerMotion($Frames) {
    # Fixed 60 Hz route. Check the actual clip and skinning palette before the
    # first gap, after recovery, on gamepad input, and after the start reloads.
    Assert-Condition ($Frames[24].game.animation.base_clip -eq 'idle_01' -and
        $Frames[1903].game.animation.base_clip -eq 'idle_01') 'No idle on spawn or restart'
    $frozen = $Frames[104].game.animation | ConvertTo-Json -Compress
    foreach ($i in 105..138) {
        Assert-Condition (($Frames[$i].game.animation | ConvertTo-Json -Compress) -eq $frozen) 'Pose changed during pause'
    }
    $strides = [ordered]@{}
    foreach ($window in @(@(191,260), @(716,770), @(1200,1250), @(1760,1810))) {
        $left = $right = 0
        foreach ($tick in $window[0]..$window[1]) {
            $pose = $Frames[$tick-1].game.animation
            Assert-Condition ($pose.state -eq 'run' -and $pose.base_clip -eq 'run_01') "Missing run at $tick"
            if ($pose.feet_dz_m -gt 0.35 -and $pose.hands_dz_m -lt -0.2) { $left++ }
            if ($pose.feet_dz_m -lt -0.35 -and $pose.hands_dz_m -gt 0.2) { $right++ }
        }
        Assert-Condition ($left -ge 4 -and $right -ge 4) "Missing opposite arm and leg swings at $window"
        $strides[$window -join '-'] = @{ left_leads=$left; right_leads=$right }
    }
    $phases = [Collections.Generic.List[string]]::new()
    $tucks = [Collections.Generic.HashSet[int]]::new()
    foreach ($row in $Frames) {
        $pose = $row.game.animation
        if (-not $phases.Count -or $phases[-1] -ne $pose.state) { $phases.Add($pose.state) }
        if ($pose.state -eq 'jump' -and ($pose.ankles_y_m[0] -gt 0.24 -and $pose.ankles_y_m[1] -gt 0.24)) {
            [void]$tucks.Add($row.game.jumps)
        }
    }
    $jumps = [regex]::Matches(($phases -join ' '), '\bjump fall land run\b').Count
    Assert-Condition ($jumps -eq 8 -and $tucks.Count -eq 8) 'Expected all eight jumps, tucks, falls, landings and recoveries'
    return @{ strides=$strides; complete_jumps=$jumps; tucks=$tucks.Count; phases=$phases }
}

function Get-LegCoverage($Image) {
    # Fixed 1280x720 chase view. Count the dark leg and sole pixels against
    # the bright deck, omitting the centre stripe, HUD and most of the shadow.
    $halves = foreach ($start in 616,642) {
        $dark = 0
        for ($y = 430; $y -lt 495; $y++) {
            for ($x = $start; $x -lt $start + 22; $x++) {
                $p = $Image.GetPixel($x,$y)
                if ((0.2126*$p.R + 0.7152*$p.G + 0.0722*$p.B) -lt 42) { $dark++ }
            }
        }
        $dark
    }
    return @{ left=$halves[0]; right=$halves[1]; difference=$halves[0]-$halves[1] }
}

function Test-VisibleStride($Coverage, $Ticks) {
    $deltas = @($Ticks | ForEach-Object { $Coverage["$_"].difference })
    $peak = $Coverage['286']
    $rest = $Coverage['25']
    Assert-Condition (@($deltas | Where-Object { $_ -gt 150 }).Count -ge 2 -and
        @($deltas | Where-Object { $_ -lt -150 }).Count -ge 2) 'No alternating leg silhouette during the first run'
    Assert-Condition (($peak.left + $peak.right) -lt 0.8 * ($rest.left + $rest.right)) 'No visible tuck near the jump apex'
}

function Get-Distribution([double[]]$Samples) {
    Assert-Condition ($Samples.Count -gt 0) 'Empty timing series'
    [Array]::Sort($Samples)
    $result = [ordered]@{ n = $Samples.Count }
    foreach ($p in 50,95,99,100) {
        $rank = [int][Math]::Ceiling($Samples.Count * $p / 100) - 1
        $result["p$p"] = [Math]::Round($Samples[$rank], 4)
    }
    return $result
}

function Get-Installation {
    return @(Get-ChildItem -LiteralPath $Game -File -Recurse | Sort-Object FullName |
        ForEach-Object { "$($_.FullName)|$($_.Length)|$($_.LastWriteTimeUtc.Ticks)" })
}

Assert-Condition ($IsWindows -and [Environment]::Is64BitOperatingSystem) 'Requires Windows x64'
$Game = (Get-Item -LiteralPath $Game).FullName
$exe = (Get-Item -LiteralPath (Join-Path $Game 'SkywayRelay.exe')).FullName
$Report = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Report)
Assert-Condition (-not (Test-Path -LiteralPath $Report)) "Choose a new report directory $Report"
Assert-Condition (-not $Report.StartsWith("$Game\", [StringComparison]::OrdinalIgnoreCase)) 'Keep reports outside the installation'
Assert-Condition (-not ($Cache -and $NoCache)) 'Use either -Cache or -NoCache'
$coldCache = $false
if (-not $NoCache) {
    if (-not $Cache) { $Cache = Join-Path $Report 'cache' }
    $Cache = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Cache)
    $coldCache = -not (Test-Path -LiteralPath $Cache)
}
$trace = Join-Path $Report 'trace'
$tape = Join-Path $Report 'input.json'
[void][IO.Directory]::CreateDirectory($Report)
$inputFile = if ($Traversal) { 'traversal-input.json' } else { 'route-input.json' }
Copy-Item -LiteralPath (Join-Path $PSScriptRoot $inputFile) -Destination $tape
$before = Get-Installation
Invoke-Player 'verify' @('--verify')
$options = @('--profile',$Profile,'--ray-backend',$RayBackend,'--report',$trace,'--replay',$tape)
if ($NoCache) { $options += '--no-cache' } else { $options += @('--cache',$Cache) }
if ($Validate) { $options += '--validate' }
if ($GpuStride) { $options += @('--gpu-stride',[string]$GpuStride) }
if ($Capture) {
    if ($Traversal) {
        $captures = @(12,26,34,39,40,44,60,85,91,99,205,249,357,363,370,376,382,500,515,525,556,603,619,650,834,860,1059,1062,1180,1282,1409,1480)
    } else {
        $strideTicks = @(191,194,197,200,203,206,209,212,215,218,221,224)
        $captures = @(25,49,123,160) + $strideTicks + @(260,275,286,298,308,315,331,487,514,520,700,1082,1083,1102,1529,1632,1805,1855,1885)
    }
    $options += @('--capture',($captures -join ','))
}
$watch = [Diagnostics.Stopwatch]::StartNew()
Invoke-Player 'route' $options
$watch.Stop()
Invoke-Player 'verify-after' @('--verify')
Assert-Condition ($null -eq (Compare-Object $before (Get-Installation))) 'Player changed the installation'

$run = Get-Content -LiteralPath "$trace/run.json" -Raw | ConvertFrom-Json -AsHashtable
$frames = @(Get-Content -LiteralPath "$trace/frames.jsonl" | ConvertFrom-Json -AsHashtable)
$first = $frames[0].game
$last = $frames[-1]
Assert-Condition ($run.packaged -and $run.writable_cache -eq (-not $NoCache)) 'Unexpected package or cache selection'
if ($coldCache) {
    foreach ($file in Get-ChildItem -LiteralPath "$Game/data/baked_dags","$Game/data/baked_vtex" -File) {
        $local = Join-Path $Cache ([IO.Path]::GetRelativePath("$Game/data",$file.FullName))
        Assert-Condition (-not (Test-Path -LiteralPath $local)) "Copied a shipped archive into the user cache: $local"
    }
}
Assert-Condition ($run.replay -and $run.fixed_hz -eq 60 -and $run.profile -eq $Profile) 'Unexpected presentation parameters'
$validation = $null
if ($Validate) {
    $validation = Get-Content -Raw -LiteralPath "$trace/validation.json" | ConvertFrom-Json -AsHashtable
    Assert-Condition ($validation.live -eq 0 -and $validation.faults -eq 0 -and $validation.created -eq $validation.destroyed) 'Resource validation failed'
    Assert-Condition ($validation.submissions -eq $frames.Count -and $validation.checked_references -gt 0) 'Incomplete submission or reference coverage'
}

if ($Traversal) {
    . (Join-Path $PSScriptRoot 'check-traversal.ps1')
    $shots = if ($Capture) { $captures } else { @() }
    $summary = Test-Traversal $frames $trace $run $shots $GpuStride
    $summary.validated = $validation
    $summary.player_sha256 = (Get-FileHash -LiteralPath $exe).Hash
    $summary.package_sha256 = (Get-FileHash -LiteralPath "$Game/package.json").Hash
    $summary | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath "$Report/summary.json" -Encoding utf8
    Write-Host "$Profile/$RayBackend traversal passed. $($frames.Count) frames. $Report/summary.json"
    return
}
Assert-Condition ($frames.Count -eq 1918 -and $last.exit -and $last.game.restarts -eq 1) 'Expected quit action after restart before tape timeout'
Assert-Condition ($frames[39].game.blocked -and $frames[39].game.arm -lt 3 -and $frames[102].game.arm -gt 5) 'Camera did not retract from pillar and recover'
Assert-Condition ($frames[78].game.arm -lt $frames[102].game.arm) 'Wheel zoom had no effect'
Assert-Condition ($frames[104].paused -and $frames[138].paused -and -not $frames[139].paused) 'Pause or resume failed'
Assert-Condition ($frames[104].step -eq $frames[138].step -and $frames[138].game.jumps -eq 0) 'Paused input moved the character'
Assert-Condition ($frames[159].game.blocked -and $frames[159].game.arm -lt 4 -and $frames[176].game.arm -gt 5) 'Raised camera clipped through overhead gate or did not recover'
$gates = [Collections.Generic.List[int]]::new()
$visited = [Collections.Generic.HashSet[int]]::new()
$platforms = [Collections.Generic.HashSet[int]]::new()
$samples = [Collections.Generic.HashSet[int]]::new()
$rendered = [Collections.Generic.List[object]]::new()
$residency = [Collections.Generic.List[int]]::new()
$hits = [ordered]@{ evicted = 0; preloaded = 0; reactivated = 0; supported = 0; finish = 0 }
$peak = [ordered]@{}
$migrations = $switchFrames = $presents = 0
$streaming = [ordered]@{ migrated_entities=0; loads=0; unloads=0; deferred_frames=0; blocking=0; commits=0; pending=0; pending_bytes=0; ready_bytes=0; activated=0; entities=0; warm=0; hlod=0; held=0 }
$reloadedPlatform = $null
$previous = $frames[0]
foreach ($row in $frames) {
    $i = $row.tick
    $state = $row.game
    $s = $row.stream
    Assert-Condition ($i -eq $row.frame -and ($i -eq 1 -or $i -eq $previous.tick + 1)) "Missing frame at $i"
    Assert-Condition ($state.active -and ($state.player -join '/') -eq ($first.player -join '/')) "Actor identity or activation changed at $i"
    Assert-Condition ($state.local_residency -eq 2 -and -not $state.waiting) "Missing nearby gameplay cell at $i"
    Assert-Condition ($s.blocking -eq 0 -and $s.commits -le $run.streaming.max_spawns_per_frame) "Streaming budget violation at $i"
    $streaming.migrated_entities += $s.migrations
    $streaming.loads += $s.in
    $streaming.unloads += $s.out
    $streaming.deferred_frames += [int]($s.deferred -gt 0)
    $streaming.blocking += $s.blocking
    foreach ($key in 'commits','pending','pending_bytes','ready_bytes','activated','entities','warm','hlod','held') {
        if ($streaming[$key] -lt $s[$key]) { $streaming[$key] = $s[$key] }
    }
    Assert-Condition ($s.in + $s.out -le $run.streaming.max_transitions_per_frame) "Transition budget exceeded at $i"
    Assert-Condition ($s.hlod -gt 0 -and $s.warm -gt 0) "Empty HLOD coverage at $i"
    if ($row.cut) { Assert-Condition ($row.epoch -eq $i) "History reset at wrong frame $i" }
    else { Assert-Condition ($row.epoch -eq $previous.epoch) "Lost camera history at $i" }
    if ($state.falls -gt $previous.game.falls) {
        Assert-Condition ($row.cut -and $previous.game.position[1] -lt -4 -and $state.checkpoint -eq 2 -and $state.support -eq 2) 'Did not recover on the previous checkpoint'
    }
    if (($state.returning -and -not $previous.game.returning) -or $state.restarts -gt $previous.game.restarts) {
        Assert-Condition ($row.cut) "Camera history survived a discontinuity at $i"
    }
    if (-not $gates.Count -or $state.checkpoint -ne $gates[-1]) { $gates.Add($state.checkpoint) }
    if ($state.finished -and -not $hits.finish) {
        Assert-Condition ($state.jumps -eq 8 -and $state.landings -eq 8 -and $state.falls -eq 1 -and $state.meters -eq 192) 'Incomplete jumps, landings, fall or distance'
        $hits.finish = $i
    }
    [void]$visited.Add($state.chunk[2])
    [void]$samples.Add($state.sample)
    Assert-Condition ($state.active_parts -eq 6) "Skin parts detached from the root at $i"
    if ($null -ne $state.support) {
        Assert-Condition (($state.visual_mask -band (1 -shl $state.support)) -ne 0) "Missing visual page above active support at $i"
        Assert-Condition (($state.platform_mask -band (1 -shl $state.support)) -ne 0) "Inactive support at $i"
        [void]$platforms.Add($state.support)
    } elseif ($state.grounded) {
        # The capsule overlaps the lip briefly even after its centre passes the edge.
        $z = ($state.position[2] + 12 + 120) % 24
        Assert-Condition ($z -le 1.5 -or $z -ge 22.5) "No collider under a grounded actor at $i"
    }
    if (-not $residency.Count -or $residency[-1] -ne $state.start_residency) { $residency.Add($state.start_residency) }
    if (-not $hits.evicted -and $state.start_residency -eq 0) { $hits.evicted = $i }
    if ($hits.evicted -and -not $hits.preloaded -and $state.start_residency -eq 1) { $hits.preloaded = $i }
    if ($hits.preloaded -and -not $hits.reactivated -and $state.start_residency -eq 2) { $hits.reactivated = $i }
    if ($hits.reactivated -and -not $hits.supported -and $null -ne $state.support -and $state.support -eq 0) {
        Assert-Condition (($state.support_entity -join '/') -ne ($first.support_entity -join '/')) 'Stale start platform after reload'
        $hits.supported = $i
        $reloadedPlatform = $state.support_entity
    }
    if (($state.chunk -join '/') -ne ($previous.game.chunk -join '/')) {
        Assert-Condition ($s.migrations -eq (1 + $state.active_parts)) "Partial character migration at $i"
        $migrations++
    } else {
        Assert-Condition ($s.migrations -eq 0) "Spurious migration at $i"
    }
    $previous = $row
    $rt = $row.render
    if ($null -eq $rt) { continue }
    $rendered.Add($rt)
    if ($null -ne $rt.present -and ($rt.present -join 'x') -eq ($run.extent -join 'x')) { $presents++ }
    $g = $rt.geometry
    $l = $rt.lighting
    Assert-RenderSample $rt $i
    if ($g.switches -gt 0) { $switchFrames++ }
    $stats = @{
        device_bytes=$rt.memory_peak; staging=$rt.staging; dag=$g.dag; selected=$g.selected; triangles=$g.triangles
        dag_hits=$g.dag_hits; streamed=$g.streamed; geom_requests=$g.requests; resident=$g.resident; geom_capacity=$g.capacity
        vt=$g.vt; tiles=$g.tiles; tile_capacity=$g.tile_capacity; uploaded=$g.tile_uploads; aggregate=$g.aggregated
        vsm=$l.vsm_requests; vsm_dirty=$l.vsm_dirty; lights=$l.lights[0]; direct=$l.direct[0]
        screen_gi=$l.gi[0]; hardware_gi=$l.gi[1]; ray_instances=$l.rays[0]; reflection_hits=$l.radiance[5]
        fallback=$g.fallback; transition_rows=$g.transition_rows; skipped=$g.skipped
        local_bytes=$rt.local_bytes; roots=$g.roots; root_capacity=$g.root_capacity; vt_requests=$g.tile_requests
        hw_shadow_queries=$l.traversal[2]; contact_queries=$l.traversal[3]; vsm_pool=$l.vsm_pool
        ray_capacity=$l.rays[1]; dag_overflow=$rt.overflow; shadow_retry=[int]$rt.shadow_retry; ray_drops=$l.rays[2]
    }
    foreach ($key in $stats.Keys) {
        if (-not $peak.Contains($key) -or $peak[$key] -lt $stats[$key]) { $peak[$key] = $stats[$key] }
    }
}
Assert-Condition (($gates -join ',') -eq '0,2,4,6,8,6,4,2,0' -and $hits.supported -gt 0 -and $hits.finish -gt $hits.supported) 'Round trip or re-entry failed'
Assert-Condition ($visited.Count -ge 9 -and $platforms.Count -eq 9 -and $migrations -ge 16 -and $samples.Count -gt 5) 'Migration, collider or UAF path not exercised'
Assert-Condition ($presents -gt 1800 -and $switchFrames -gt 0) 'Missing window output or HLOD transitions'
foreach ($k in 'dag','selected','triangles','dag_hits','streamed','geom_requests','vt','vt_requests','uploaded','aggregate','lights','direct') {
    Assert-Condition ($peak[$k] -gt 0) "Missing production counter $k"
}
if ($Profile -in 'vsm','screen') { Assert-Condition ($peak.vsm -gt 0 -and $peak.vsm_dirty -gt 0) 'No VSM requests or updates' }
if ($Profile -eq 'screen') {
    Assert-Condition ($peak.ray_instances -eq 0 -and $peak.screen_gi -gt 0 -and $peak.hardware_gi -eq 0) 'Did not run the screen fallback'
} elseif ($Profile -eq 'hardware' -or $RayBackend -ne 'auto') {
    Assert-Condition ($peak.ray_instances -gt 0 -and $peak.hardware_gi -gt 0 -and $peak.reflection_hits -gt 0) 'Missing hardware ray evidence'
}

Assert-Condition ($streaming.loads -gt 0 -and $streaming.unloads -gt 0) 'No streamed cell turnover'
Assert-Condition ($peak.skipped -eq 0) 'Static representation transition dropped'
if ($Profile -eq 'hardware') { Assert-Condition ($peak.hw_shadow_queries -gt 0) 'No hardware local light shadow queries' }
if ($Profile -eq 'screen') { Assert-Condition ($peak.contact_queries -gt 0 -and $peak.hw_shadow_queries -eq 0) 'Missing contact fallback or unexpected hardware queries' }
# Same 1,656 samples for each route. Wall time includes the previous frame's
# presentation work. Queue timestamps can overlap, so keep them separate.
$steady = $frames[180..1835]
$timings = [ordered]@{}
foreach ($key in 'wall_ms','gt_ms','stream_ms','move_ms','anim_ms','migration_ms','extract_ms') {
    $timings[$key] = Get-Distribution ($steady | ForEach-Object { $_[$key] })
}
foreach ($key in 'rt_ms','wait_ms','submit_ms') {
    $timings[$key] = Get-Distribution ($rendered | Where-Object { $_.id -ge 181 -and $_.id -le 1836 } | ForEach-Object { $_[$key] })
}
$spikes = @($steady | Where-Object { $_.wall_ms -gt (1000/60) } | Select-Object -Property tick,wall_ms)
$passes = [Collections.Generic.HashSet[string]]::new()
$queues = @{}
if ($GpuStride) {
    foreach ($sample in (Get-Content -LiteralPath "$trace/gpu.jsonl" | ConvertFrom-Json -AsHashtable)) {
        if ($sample.frame -lt 181 -or $sample.frame -gt 1836) { continue }
        $cost = @{}
        foreach ($batch in $sample.batches) {
            $queue = $batch.queue
            $cost[$queue] += $batch.ms
            foreach ($pass in $batch.passes) { [void]$passes.Add($pass[0]) }
        }
        foreach ($queue in $cost.Keys) { $queues[$queue] += ,$cost[$queue] }
    }
    foreach ($queue in $queues.Keys) { $timings["gpu_$queue"] = Get-Distribution $queues[$queue] }
    foreach ($name in 'GiScheduleRays','Gi12Resolve','MegaLightsDirect','ReflectionComposite','CasBloomAcesTonemapPass','HudComposite') {
        Assert-Condition ($passes.Contains($name)) "No timestamp for $name"
    }
    Assert-Condition ($passes.Contains('ClusterInstancesSeedPass') -and $passes.Contains('ClusterOcclusionPass1')) 'Missing Cluster DAG visibility work'
    if ($Profile -in 'screen','vsm') { Assert-Condition ($passes.Contains('VsmRasterDirtyPages')) 'Missing VSM production pass' }
    if ($Profile -eq 'hardware') { Assert-Condition ($passes.Contains('MegaGeometryRayShadows')) 'Missing hardware ray shadows' }
    if ($RayBackend -eq 'khr' -and $Profile -ne 'screen') {
        Assert-Condition ($passes.Contains('RaySceneBuildKhrBLAS') -and $passes.Contains('RaySceneBuildKhrTLAS')) 'Missing KHR BLAS or TLAS'
    }
    if ($RayBackend -eq 'khr-tlas' -and $Profile -ne 'screen') {
        Assert-Condition ($passes.Contains('MegaGeometryBuildTLAS') -and $passes.Contains('ClasPageBuildImplicit')) 'Missing CLAS with KHR TLAS'
    }
    if ($Profile -eq 'screen') { Assert-Condition ($passes.Contains('ScreenReflections')) 'Missing SSR' }
    if ($peak.ray_instances -gt 0) { Assert-Condition ($passes.Contains('HybridReflections')) 'Missing hardware reflection tracing' }
}

$animation = Test-RunnerMotion $frames
$images = [ordered]@{}
if ($Capture) {
    Add-Type -AssemblyName System.Drawing
    $coverage = [ordered]@{}
    Assert-Condition (($run.captures -join ',') -eq ($captures -join ',')) 'Missing requested motion captures'
    foreach ($n in $run.captures) {
        $image = [Drawing.Bitmap]::new((Join-Path $trace ('{0:D6}.png' -f $n)))
        try {
            Assert-Condition ($image.Width -eq 1280 -and $image.Height -eq 720) 'Wrong capture size'
            if ($n -in $strideTicks -or $n -in 25,286) { $coverage["$n"] = Get-LegCoverage $image }
            $accent = $image.GetPixel(22,28)
            $rgb = if ($frames[$n-1].game.returning) { '255,185,86' } else { '101,244,224' }
            Assert-Condition ((@($accent.R,$accent.G,$accent.B) -join ',') -eq $rgb) "Missing or stale HUD at $n"
            $sum = $sum2 = $count = 0.0
            for ($y = 96; $y -lt 640; $y += 8) {
                for ($x = 4; $x -lt 1280; $x += 8) {
                    $pixel = $image.GetPixel($x,$y)
                    $v = 0.2126*$pixel.R + 0.7152*$pixel.G + 0.0722*$pixel.B
                    $sum += $v
                    $sum2 += $v*$v
                    $count++
                }
            }
            $mean = $sum / $count
            $contrast = [Math]::Sqrt([Math]::Max(0.0,$sum2/$count - $mean*$mean))
            Assert-Condition ($mean -gt 10 -and $mean -lt 245 -and $contrast -gt 15) "Blank or clipped output at $n"
            $images["$n"] = @{ mean = [Math]::Round($mean,2); std = [Math]::Round($contrast,2); accent = $rgb }
        } finally {
            $image.Dispose()
        }
    }
    Test-VisibleStride $coverage $strideTicks
    $animation.leg_pixels = $coverage
}

$summary = [ordered]@{
    animation=$animation
    device=$run.device; profile=$run.profile; backend=$run.ray_backend; new_cache=$coldCache; writable_cache=$run.writable_cache; gpu_stride=$GpuStride
    route_s=$watch.Elapsed.TotalSeconds; frames=$frames.Count; present_samples=$presents; sampled_gpu_passes=@($passes | Sort-Object)
    validated=$validation; screenshots=$images; checkpoints=$gates; start_residency=$residency; milestones=$hits
    actor=$first.player; distinct_samples=$samples.Count; migration_frames=$migrations; hlod_switch_frames=$switchFrames
    first_platform=$first.support_entity; reloaded_platform=$reloadedPlatform; streaming=$streaming
    peaks=$peak; steady_ms=$timings; startup_ms=(Get-Distribution ($frames[0..179] | ForEach-Object { $_.wall_ms }))
    coldest_tick=($frames[0..179] | Sort-Object wall_ms -Descending | Select-Object -First 1 -Property tick,wall_ms)
    over_16_67ms=$spikes; over_33_33ms=@($spikes | Where-Object { $_.wall_ms -gt (1000/30) }).Count
    player_sha256=(Get-FileHash -LiteralPath $exe).Hash; package_sha256=(Get-FileHash -LiteralPath "$Game/package.json").Hash
}
$summary | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath "$Report/summary.json" -Encoding utf8
Write-Host "$Profile/$RayBackend passed. $($frames.Count) frames. $migrations migration frames. $switchFrames frames with HLOD transitions. $Report/summary.json"
