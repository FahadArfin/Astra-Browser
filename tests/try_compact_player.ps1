#requires -Version 7.0
<#
.SYNOPSIS
Open one private Astra player to try the experimental V8 memory setting.
.DESCRIPTION
This is a local development comparison. Close the window to end the trial.
Use -Default for the same private launch without the memory switch.
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidatePattern('^https://(?:(?:(?:www|m)\.)?(?:youtube\.com|twitch\.tv)|youtu\.be)/')]
    [string]$Url,
    [string]$Exe = (Join-Path $PSScriptRoot '..\dist\astra.exe'),
    [switch]$Default
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'This experiment requires Windows and WebView2.' }
if ($env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS) {
    throw 'Use a shell without inherited WebView2 switches for this comparison.'
}
$path = (Resolve-Path -LiteralPath $Exe).ProviderPath
if ([IO.Path]::GetFileName($path) -ne 'astra.exe') { throw 'Select the Astra release executable.' }
$start = [Diagnostics.ProcessStartInfo]::new($path)
$start.UseShellExecute = $false
$testRoot = [IO.Path]::Combine([IO.Path]::GetTempPath(), 'astra-player-' + [Guid]::NewGuid().ToString('N'))
foreach ($argument in @('--data-dir', $testRoot, '--private', '--no-first-run', '--no-restore', '--lightweight-player', $Url)) {
    $start.ArgumentList.Add($argument)
}
if (-not $Default) {
    $start.Environment['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = '--js-flags=--optimize-for-size'
}
if ($PSCmdlet.ShouldProcess('Private Astra player', 'Launch local comparison')) {
    $process = [Diagnostics.Process]::Start($start)
    $process.Dispose()
}
