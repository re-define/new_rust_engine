#requires -Version 7.0
# Respect the active target directory and target triple. Never guess a path
# under target/release or reuse the executable from an earlier invocation.
function Build-ReleaseBinary {
    param([string]$Name, [string[]]$Options = @(), [string]$Log)
    $build = @('build','--release','--locked','--package',$Name,'--bin',$Name,'--message-format=json-render-diagnostics') + $Options
    if ($Log) {
        $messages = & cargo @build 2> $Log
        $code = $LASTEXITCODE
        Get-Content -LiteralPath $Log | Write-Host
    } else {
        $messages = & cargo @build
        $code = $LASTEXITCODE
    }
    if ($code -ne 0) { throw "$Name build failed (cargo exit $code)" }
    $binaries = @(
        foreach ($line in $messages) {
            $record = ConvertFrom-Json -InputObject $line -AsHashtable
            if ($record.reason -ceq 'compiler-artifact' -and $record.target.name -ceq $Name -and
                $record.target.kind -ccontains 'bin' -and $record.executable) {
                $record.executable
            }
        }
    )
    if ($binaries.Count -ne 1 -or !(Test-Path -LiteralPath $binaries[0] -PathType Leaf)) {
        throw "Expected exactly one $Name binary from Cargo"
    }
    return $binaries[0]
}
