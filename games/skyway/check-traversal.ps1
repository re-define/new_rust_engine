# Loaded by verify.ps1 after the independent game has exited and verified its
# installation. The tape submits buttons and axes only. Frame numbers are 1-based.
function Test-TraversalMoves($f) {
    $g = @($f.game)
    Assert-Condition ($g[37].movement.window -eq $false -and $g[38].movement.window) 'Missing dash timing edge'
    Assert-Condition ($g[41].movement.action -eq 'dash_jump' -and $g[41].velocity[2] -lt -19 -and
        $g[41].velocity[1] -gt 5 -and $g[41].movement.bars -lt 1.2) 'Dash jump lost its launch or cost'
    Assert-Condition ($g[55].movement.gain -and -not $g[56].movement.gain) 'Incorrect air control duration'
    Assert-Condition ($g[82].grounded -and $g[83].movement.action -eq 'slide' -and
        $g[91].movement.action -eq 'slide_jump' -and $g[91].velocity[2] -lt -17) 'Lost momentum at landing or slide jump'

    $left = $g[203]
    $right = $g[248]
    Assert-Condition ($left.movement.walls -eq 1 -and $left.velocity[0] -gt 3 -and $left.movement.bars -eq 3 -and
        $right.movement.walls -eq 2 -and $right.velocity[0] -lt -3 -and $right.movement.bars -eq 2.5 -and
        $right.velocity[1] -gt 5 -and $right.velocity[1] -lt $left.velocity[1]) 'Expected two opposing kicks with fatigue'

    Assert-Condition ($g[351].movement.action -eq 'mantle' -and $g[374].grounded -and
        [math]::Abs($g[374].position[1] - 1.5) -lt 0.02 -and $g[375].movement.action -eq 'mantle_glide' -and
        $g[375].velocity[2] -lt -13 -and $g[376].movement.action -eq 'slide') 'Failed ledge climb and glide'
    foreach ($index in 509..518) {
        $runner = $g[$index]
        Assert-Condition ($runner.movement.low -and $runner.jumps -eq 0 -and $runner.lowered -gt 0.95 -and
            $runner.arm -gt 4.5 -and $f[$index].eye[1] -lt 1.08) 'Low tunnel crushed the camera or allowed a blocked jump'
    }
    Assert-Condition (-not $g[519].movement.low -and $g[519].position[2] -lt -6 -and
        $g[555].lowered -lt 0.02 -and $g[555].arm -gt 4) 'Failed to stand up or release the tunnel camera'

    $drop = $g[649]
    Assert-Condition ($g[600].movement.action -eq 'air_jump' -and $g[609].movement.action -eq 'air_dash' -and
        [math]::Abs($g[609].position[1] - $g[634].position[1]) -lt 0.002 -and $drop.movement.action -eq 'down_dash' -and
        $drop.velocity[1] -lt -20 -and $drop.movement.air_jump_spent -and $drop.movement.air_dash_spent -and
        $drop.movement.down_dash_spent -and $drop.movement.bars -lt 0.8 -and $g[652].grounded) 'Pad air action chain failed'
    Assert-Condition ($g[832].movement.action -eq 'slide' -and $g[832].position[1] -gt 0.75 -and
        $g[832].velocity[2] -gt -8 -and $g[854].velocity[2] -lt -8.2 -and $g[854].position[1] -lt 0.2) 'No acceleration down the ramp'
    Assert-Condition (-not $g[1058].grounded -and $g[1058].movement.window -and
        $g[1059].movement.action -eq 'dash_jump' -and $g[1100].grounded) 'Running off the lip cancelled the dash jump'
    Assert-Condition ($g[1179].jumps -eq 0 -and -not $g[1179].movement.window -and
        $g[1281].movement.bars -lt 0.5 -and $g[1281].movement.action -eq 'run') 'Mistimed jump or unaffordable dash accepted'
    Assert-Condition (-not $g[1409].movement.low -and $g[1409].position[2] -gt -3.2 -and
        [math]::Abs($g[1409].velocity[2]) -lt 0.2) 'Standing capsule passed the low bar'
    Assert-Condition ($g[1451].movement.bars -eq 3 -and $g[1451].movement.action -eq 'idle' -and
        $g[1451].jumps -eq 0 -and $g[1479].paused) 'Restart or pause retained traversal state'

    # Read the evaluated skinning palette as well as state-machine names.
    $dash = $g[33].animation
    $slide = $g[514].animation
    $pull = $g[362].animation
    Assert-Condition ($dash.state -eq 'dash' -and $dash.feet_dz_m -gt 0.5 -and $dash.hands_dz_m -lt -0.5 -and
        $slide.state -eq 'slide' -and $slide.feet_dz_m -gt 0.5 -and $slide.hands_dz_m -gt 0.3 -and
        $pull.state -eq 'mantle' -and [math]::Abs($pull.hands_dz_m) -lt 0.1 -and
        $g[369].animation.feet_dz_m -gt $pull.feet_dz_m + 0.1 -and $g[602].animation.state -eq 'double_jump') 'Missing UAF traversal poses'
}

function Test-TraversalImages($trace, $samples, $shots) {
    Add-Type -AssemblyName System.Drawing
    foreach ($tick in $shots) {
        $image = [Drawing.Bitmap]::new((Join-Path $trace ('{0:D6}.png' -f $tick)))
        try {
            Assert-Condition ($image.Width -eq 1280 -and $image.Height -eq 720) 'Wrong traversal capture size'
            $runner = $samples[$tick-1].game
            if (-not $runner.paused) {
                $c = $image.GetPixel(505,667)
                $color = if ($runner.movement.window) { '80,173,255' } elseif ($runner.movement.bars -lt 1) { '255,185,86' } else { '101,244,224' }
                Assert-Condition ((@($c.R,$c.G,$c.B) -join ',') -eq $color) "Missing stamina fill at $tick"
                $cue = $image.GetPixel(583,543)
                Assert-Condition (((@($cue.R,$cue.G,$cue.B) -join ',') -eq '80,173,255') -eq $runner.movement.window) "Mistimed dash cue at $tick"
            }
            if ($tick -in 1430..1432) {
                # The left end of the distance bar must clear on the same paused frame.
                $bar = $image.GetPixel(40,58)
                $color = if ($tick -eq 1430) { '101,244,224' } else { '49,73,90' }
                Assert-Condition ((@($bar.R,$bar.G,$bar.B) -join ',') -eq $color) "Stale recovery HUD at $tick"
            }
            if ($tick -eq 515) {
                # A retracted camera used to fill the lower half with the robot's head.
                $gold = 0
                for ($y = 310; $y -lt 615; $y += 4) {
                    for ($x = 80; $x -lt 1200; $x += 4) {
                        $p = $image.GetPixel($x,$y)
                        if ($p.R -gt 40 -and $p.R -gt 1.2*$p.G -and $p.G -gt 1.8*$p.B) { $gold++ }
                    }
                }
                Assert-Condition ($gold -gt 10 -and $gold -lt 2500) "Unusable slide framing ($gold gold samples)"
            }
        } finally {
            $image.Dispose()
        }
    }
    return $gold
}

function Test-PausedRecovery($samples) {
    $before, $back = $samples[1429..1430]
    Assert-Condition ($before.game.paused -and $before.game.meters -gt 8 -and
        $before.game.chunk[2] -lt 0) 'Paused recovery must start beyond the first cell'
    Assert-Condition ($back.cut -and $back.epoch -eq $back.tick -and
        $back.stream.migrations -eq 7) 'Expected a single full-actor migration and history reset'
    foreach ($sample in $samples[1430..1434]) {
        $runner = $sample.game
        Assert-Condition ($runner.paused -and $sample.step -eq $before.step -and
            $runner.meters -eq 0 -and $runner.checkpoint -eq 0 -and $runner.support -eq 0 -and
            ($runner.chunk -join ',') -eq '0,0,0' -and ($runner.position -join ',') -eq '6,0,6') 'Paused recovery failed to commit the checkpoint immediately'
    }
    foreach ($sample in $samples[1431..1436]) {
        Assert-Condition (-not $sample.cut -and $sample.epoch -eq $back.epoch -and
            $sample.stream.migrations -eq 0) 'Repeated recovery after a paused teleport'
    }
    $resume, $next = $samples[1435..1436]
    Assert-Condition (-not $resume.game.paused -and $resume.step -eq $before.step -and
        $next.step -eq $before.step + 1 -and $next.game.support -eq 0) 'Simulation did not resume on the next step'
}

function Test-Traversal($samples, $trace, $run, $shots, $stride) {
    Assert-Condition ($samples.Count -eq 1487 -and $samples[-1].exit -and $samples[-1].game.restarts -eq 9) 'Incomplete traversal route'
    Test-TraversalMoves $samples
    Test-PausedRecovery $samples
    $presented = 0
    $switches = 0
    $migrations = 0
    $actions = [Collections.Generic.HashSet[string]]::new()
    foreach ($row in $samples) {
        $g = $row.game
        $s = $row.stream
        [void]$actions.Add($g.movement.action)
        Assert-Condition ($g.active -and $g.active_parts -eq 6 -and $g.falls -eq 0 -and
            $g.movement.bars -ge 0 -and $g.movement.bars -le 3) "Actor or stamina invalid at $($row.tick)"
        Assert-Condition ($s.in + $s.out -le $run.streaming.max_transitions_per_frame -and
            $s.hlod -gt 0 -and $s.warm -gt 0) "Invalid streaming coverage at $($row.tick)"
        if ($s.migrations -gt 0) {
            Assert-Condition ($s.migrations -eq 1 + $g.active_parts) "Partial actor at $($row.tick)"
            $migrations++
        }
        $rt = $row.render
        if ($null -eq $rt) { continue }
        Assert-RenderSample $rt $row.tick
        if (($rt.present -join 'x') -eq ($run.extent -join 'x')) { $presented++ }
        if ($rt.geometry.switches -gt 0) { $switches++ }
        Assert-Condition ($rt.geometry.skipped -eq 0) 'Dropped HLOD transition'
    }
    Assert-Condition ($presented -gt 1400 -and $switches -gt 0 -and $migrations -ge 8) 'Insufficient presentation or cross-cell coverage'
    $gold = $null
    if ($shots) {
        Assert-Condition (($run.captures -join ',') -eq ($shots -join ',')) 'Missing traversal captures'
        $gold = Test-TraversalImages $trace $samples $shots
    }
    $steady = $samples[180..1448]
    $times = [ordered]@{}
    foreach ($name in 'wall_ms','gt_ms','move_ms','anim_ms','stream_ms') {
        $times[$name] = Get-Distribution ($steady | ForEach-Object { $_[$name] })
    }
    if ($stride) {
        $graphics = @()
        $hud = $false
        foreach ($sample in (Get-Content -LiteralPath "$trace/gpu.jsonl" | ConvertFrom-Json -AsHashtable)) {
            if ($sample.frame -lt 181 -or $sample.frame -gt 1449) { continue }
            $ms = 0.
            foreach ($batch in $sample.batches) {
                if ($batch.queue -eq 'Graphics') { $ms += $batch.ms }
                foreach ($pass in $batch.passes) { $hud = $hud -or $pass[0] -eq 'HudComposite' }
            }
            if ($ms -gt 0) { $graphics += $ms }
        }
        Assert-Condition $hud 'Missing HUD timestamp'
        $times.gpu_graphics = Get-Distribution $graphics
    }
    return [ordered]@{
        profile=$run.profile; device=$run.device; frames=$samples.Count; presented=$presented
        actions=@($actions | Sort-Object); migration_frames=$migrations; hlod_switch_frames=$switches
        slide_arm=$samples[514].game.arm; tunnel_gold_samples=$gold; captures=@($run.captures).Count
        steady_ms=$times; over_16_67ms=@($steady | Where-Object { $_.wall_ms -gt (1000/60) }).Count
    }
}
