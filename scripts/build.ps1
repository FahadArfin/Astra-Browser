#Requires -Version 7.0

[CmdletBinding()]
param(
    [ValidateRange(1, 64)]
    [int]$Jobs = 2,

    [string]$TargetDir = (Join-Path $PSScriptRoot '..\target'),

    [string]$OutputDir = (Join-Path $PSScriptRoot '..\dist')
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-BuildStep([string]$Name, [string]$Executable, [string[]]$Arguments) {
    Write-Host "`n$Name"
    & $Executable @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Name failed with exit code $LASTEXITCODE."
    }
}

if (-not $IsWindows) {
    throw 'The Astra Browser release build requires Windows and the MSVC toolchain.'
}

$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$targetRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($TargetDir)
$releaseRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
$targetTriple = 'x86_64-pc-windows-msvc'
$cargoBin = Join-Path $HOME '.cargo\bin'
$cargo = Join-Path $cargoBin 'cargo.exe'
if (-not (Test-Path -LiteralPath $cargo -PathType Leaf)) {
    $cargo = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source
    $cargoBin = Split-Path -Parent $cargo
}
$npm = (Get-Command npm.cmd -CommandType Application | Select-Object -First 1).Source
$companion = Join-Path $repoRoot 'extensions\companion'
$cargoOptions = @('--locked', '--target-dir', $targetRoot, '--jobs', "$Jobs")

$previousPath = $env:Path
Push-Location -LiteralPath $repoRoot
try {
    $env:Path = "$cargoBin$([IO.Path]::PathSeparator)$previousPath"

    Invoke-BuildStep 'Project Cargo version' $cargo @('--version', '--verbose')
    $hostDetails = & (Join-Path $cargoBin 'rustc.exe') -vV
    if ($LASTEXITCODE -ne 0 -or $hostDetails -notcontains "host: $targetTriple" -or
        ($env:CARGO_BUILD_TARGET -and $env:CARGO_BUILD_TARGET -ne $targetTriple)) {
        throw "Use a native $targetTriple Rust toolchain without a cross-compilation override."
    }
    Invoke-BuildStep 'Rust formatting check' $cargo @('fmt', '--all', '--', '--check')
    Invoke-BuildStep 'Rust Clippy check' $cargo (@('clippy', '--workspace', '--all-targets') + $cargoOptions + @('--', '-D', 'warnings'))
    Invoke-BuildStep 'Rust workspace tests' $cargo (@('test', '--workspace', '--all-targets') + $cargoOptions)
    Invoke-BuildStep 'Migration companion tests' $npm @('test', '--prefix', $companion)
    Invoke-BuildStep 'Windows x64 release build' $cargo (@('build', '--release', '--bin', 'astra') + $cargoOptions)

    $releaseExe = Join-Path $targetRoot 'release\astra.exe'
    $packageScript = Join-Path $repoRoot 'packaging\package.ps1'
    & $packageScript -ExePath $releaseExe -OutputDir $releaseRoot
}
finally {
    $env:Path = $previousPath
    Pop-Location
}
