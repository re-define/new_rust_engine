#requires -Version 7.0
# Run from the exported directory with no Cargo, source tree or SDK search paths.
function Invoke-Player {
    param([string]$Name, [string[]]$Options, [string]$ExpectedFailure, [switch]$CloseStdout)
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
        # A GUI player can outlive the shell pipeline that launched it.
        if ($CloseStdout) { $process.StandardOutput.Close() }
        else { $stdout = $process.StandardOutput.ReadToEndAsync() }
        $stderr = $process.StandardError.ReadToEndAsync()
        $timeout = -not $process.WaitForExit(300000)
        if ($timeout) {
            $process.Kill($true)
            $process.WaitForExit()
        }
        $log = Join-Path $Report "$Name.log"
        $diagnostic = if ($CloseStdout) { '' } else { $stdout.GetAwaiter().GetResult() }
        $diagnostic += $stderr.GetAwaiter().GetResult()
        Set-Content -LiteralPath $log -Value $diagnostic -Encoding utf8
        if ($timeout) { throw "$Name timed out. See $log" }
        if ($ExpectedFailure) {
            if ($process.ExitCode -eq 0 -or -not $diagnostic.Contains($ExpectedFailure)) {
                throw "$Name did not reject $ExpectedFailure. See $log"
            }
        } elseif ($process.ExitCode -ne 0) {
            throw "$Name returned $($process.ExitCode). See $log"
        }
    } finally {
        $process.Dispose()
    }
}
