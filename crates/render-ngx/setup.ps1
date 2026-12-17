# Optional Win64 developer setup. See docs/modules/render-ngx.md and NVIDIA's
# SDK license before use. Never download during cargo build or engine startup.
[CmdletBinding()]
param([string]$SdkRoot = $env:NGX_SDK_ROOT)

$ErrorActionPreference = 'Stop'
if (-not $SdkRoot) { $SdkRoot = Join-Path $PSScriptRoot '..\..\target\ngx-sdk' }
$SdkRoot = [IO.Path]::GetFullPath($SdkRoot)
$tag = 'v310.9.16'
$commit = '9981c6350dc58c0ce21f024fd65e31e851c31689'
$files = [ordered]@{
    'x64/nvsdk_ngx_d.lib' = 'BC43DF9EC032004FDE681D3E3AFD01CDE239E03A0125B822E88674C84287F99C'
    'x64/nvsdk_ngx_s.lib' = '7B9A5239C1145AF5F645AB472AA066F9EA79DB36AC819562312AAE69D65F3765'
    'rel/nvngx_dlss.dll' = 'D00B5B0AB29C3CA101B70C3A5ECB3A01B7EF33766A3383A28A18623083E6123E'
    'rel/nvngx_dlssd.dll' = 'B49435AE346F227FEAFE7BBE937D88277EA0EE7323975EC06488F377FDB46CEE'
}

function Invoke-DlssGit {
    & git @args
    if ($LASTEXITCODE -ne 0) { throw "Git failed with exit code $LASTEXITCODE" }
}

$install = -not (Test-Path -LiteralPath $SdkRoot)
if ($install) {
    Invoke-DlssGit clone --no-checkout --filter=blob:none --single-branch --depth 1 --branch $tag https://github.com/NVIDIA/DLSS.git $SdkRoot
} elseif (-not (Test-Path -LiteralPath (Join-Path $SdkRoot '.git'))) {
    throw "Existing directory will not be modified. Use a fresh path or configure your own SDK with NGX_SDK_ROOT."
}
$head = Invoke-DlssGit -C $SdkRoot rev-parse HEAD
if ($head -ne $commit) { throw "Expected DLSS $commit, found $head. Existing checkout was not changed." }
if ($install) {
    $patterns = @('/include/', '/LICENSE.txt', '/README.md')
    $patterns += $files.Keys | ForEach-Object { "/lib/Windows_x86_64/$_" }
    Invoke-DlssGit -C $SdkRoot sparse-checkout set --no-cone @patterns
    Invoke-DlssGit -C $SdkRoot checkout --detach $commit
}
Invoke-DlssGit -C $SdkRoot diff --exit-code HEAD -- include
foreach ($key in $files.Keys) {
    $path = Join-Path $SdkRoot "lib\Windows_x86_64\$key"
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $files[$key]) {
        throw "Hash mismatch for $path"
    }
    if ($key.EndsWith('.dll')) {
        $signature = Get-AuthenticodeSignature -LiteralPath $path
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'NVIDIA Corporation') {
            throw "Cannot verify NVIDIA signature for $path"
        }
    }
}
Write-Output "Verified DLSS $tag in $SdkRoot"
