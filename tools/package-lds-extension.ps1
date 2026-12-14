param(
    [string]$OutputPath
)
$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $OutputPath) {
    $OutputPath = Join-Path $repoRoot 'target\packages\lds.alarm-extension'
}
Push-Location $repoRoot
try {
    rtk cargo build -p lds-alarm-extension --target wasm32-unknown-unknown --release
    if ($LASTEXITCODE -ne 0) { throw 'LDS extension build failed' }
    $wasmPath = Join-Path $repoRoot 'target\wasm32-unknown-unknown\release\lds_alarm_extension.wasm'
    $manifestPath = Join-Path $repoRoot 'extensions\lds\manifest.json'
    $package = @{
        manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        wasmBase64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($wasmPath))
    }
    $resolvedOutput = [IO.Path]::GetFullPath($OutputPath)
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($resolvedOutput)) | Out-Null
    [IO.File]::WriteAllText($resolvedOutput, ($package | ConvertTo-Json -Depth 10 -Compress), [Text.UTF8Encoding]::new($false))
    Write-Output "Built extension: $resolvedOutput"
} finally {
    Pop-Location
}
