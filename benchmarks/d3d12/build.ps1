#requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SourceRepository,
    [Parameter(Mandatory)][string]$GStreamerSdk,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][long]$AdapterLuid,
    [uint32]$AdapterIndex = 0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') {
    throw 'Run this script from a Visual Studio x64 Native Tools environment.'
}
foreach ($program in 'git.exe', 'tar.exe', 'cl.exe', 'link.exe') {
    Get-Command $program -ErrorAction Stop | Out-Null
}

$sourceRepo = (Resolve-Path -LiteralPath $SourceRepository).ProviderPath
$sdk = (Resolve-Path -LiteralPath $GStreamerSdk).ProviderPath
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if (Test-Path -LiteralPath $output) {
    throw "Choose a new output directory. Already exists: $output"
}

$expectedCommit = 'e6ee9e63e033b9c8e343ba0bdfa7590ef81449ee'
$commit = & git.exe -C $sourceRepo rev-parse --verify 'refs/tags/1.26.11^{commit}'
if ($LASTEXITCODE -ne 0 -or $commit -ne $expectedCommit) {
    throw 'The source repository must contain the verified GStreamer 1.26.11 tag.'
}

$sdkHeaders = Join-Path $sdk 'include/gstreamer-1.0'
$versionHeader = Get-Content -LiteralPath (Join-Path $sdkHeaders 'gst/gstversion.h') -Raw
foreach ($definition in @('MAJOR\s+\(1\)', 'MINOR\s+\(26\)', 'MICRO\s+\(11\)', 'NANO\s+\(0\)')) {
    if ($versionHeader -notmatch "(?m)^#define GST_VERSION_${definition}\s*$") {
        throw 'The GStreamer SDK headers must be from version 1.26.11.'
    }
}

$source = Join-Path $output 'source'
$objects = Join-Path $output 'objects'
$runtime = Join-Path $output 'runtime'
$runtimeBin = Join-Path $runtime 'bin'
$runtimePlugins = Join-Path $runtime 'lib/gstreamer-1.0'
$runtimeHelpers = Join-Path $runtime 'libexec/gstreamer-1.0'
New-Item -ItemType Directory -Path $source, $objects, $runtimeBin, $runtimePlugins, $runtimeHelpers | Out-Null

$bad = 'subprojects/gst-plugins-bad'
$plugin = "$bad/sys/d3d12"
$gstLibraries = "$bad/gst-libs/gst"
$units = @('plugin.cpp', 'gstd3d12h264dec.cpp', 'gstd3d12av1dec.cpp',
    'gstd3d12decoder.cpp', 'gstd3d12decodercpbpool.cpp')
$pluginHeaders = @('gstd3d12h264dec.h', 'gstd3d12av1dec.h',
    'gstd3d12decoder.h', 'gstd3d12decodercpbpool.h', 'gstd3d12pluginutils.h')
$supportDirectories = @("$gstLibraries/d3d12", "$gstLibraries/d3dshader", "$gstLibraries/dxva", "$gstLibraries/codecs")
$supportFiles = & git.exe -C $sourceRepo ls-tree -r --name-only $commit -- @supportDirectories
if ($LASTEXITCODE -ne 0) {
    throw 'Could not list the GStreamer support headers.'
}
$archiveFiles = @("$bad/COPYING") +
    @(($units + $pluginHeaders) | ForEach-Object { "$plugin/$_" }) +
    @($supportFiles | Where-Object { $_.EndsWith('.h') })
$archive = Join-Path $output 'gstreamer-1.26.11-source.tar'
& git.exe -C $sourceRepo archive --format=tar -o $archive $commit -- @archiveFiles
if ($LASTEXITCODE -ne 0) {
    throw 'Could not archive the verified GStreamer sources.'
}
& tar.exe -xf $archive -C $source
if ($LASTEXITCODE -ne 0) {
    throw 'Could not extract the verified GStreamer sources.'
}

# An independent repository makes patch paths relative to the extracted tree
# even when the output directory is inside an unrelated Git checkout.
& git.exe -C $source init --quiet
if ($LASTEXITCODE -ne 0) {
    throw 'Could not initialize the extracted source directory.'
}
$patch = Join-Path $PSScriptRoot 'decoder-only.patch'
& git.exe -C $source apply --check --whitespace=error -- $patch
if ($LASTEXITCODE -ne 0) {
    throw 'The decoder patch did not match the verified source.'
}
& git.exe -C $source apply --whitespace=error -- $patch
if ($LASTEXITCODE -ne 0) {
    throw 'Could not apply the decoder patch.'
}

$pluginSource = Join-Path $source $plugin
$luidBits = [BitConverter]::ToUInt64([BitConverter]::GetBytes($AdapterLuid), 0).ToString('X16')
$adapterHeader = Join-Path $pluginSource 'benchmark-adapter-config.h'
Set-Content -LiteralPath $adapterHeader -Encoding ascii -Value @"
#pragma once
#define PACKAGE "gstreamer"
#define GST_BENCHMARK_ADAPTER_INDEX ${AdapterIndex}u
#define GST_BENCHMARK_ADAPTER_LUID_BITS 0x${luidBits}ull
"@

$compileArgs = @('/nologo', '/c', '/O2', '/std:c++17', '/EHsc', '/MD', '/utf-8',
    '/DGST_USE_UNSTABLE_API', "/I$sdkHeaders",
    "/I$(Join-Path $sdk 'include/glib-2.0')", "/I$(Join-Path $sdk 'lib/glib-2.0/include')",
    "/I$source", "/I$(Join-Path $source "$bad/gst-libs")")
$compileArgs += @($units | ForEach-Object { Join-Path $pluginSource $_ })
$pluginDll = Join-Path $runtimePlugins 'gstd3d12.dll'
$linkArgs = @('/nologo', '/DLL', "/OUT:$pluginDll", '/IMPLIB:gstd3d12.lib',
    "/LIBPATH:$(Join-Path $sdk 'lib')", '/OPT:REF', '/OPT:ICF')
$linkArgs += @($units | ForEach-Object { [IO.Path]::ChangeExtension($_, '.obj') })
$linkArgs += @('gstd3d12-1.0.lib', 'gstdxva-1.0.lib', 'gstcodecs-1.0.lib',
    'gstcodecparsers-1.0.lib', 'gstvideo-1.0.lib', 'gstbase-1.0.lib',
    'gstreamer-1.0.lib', 'gobject-2.0.lib', 'glib-2.0.lib')

Push-Location -LiteralPath $objects
try {
    & cl.exe @compileArgs
    if ($LASTEXITCODE -ne 0) {
        throw 'The GStreamer decoder sources did not compile.'
    }
    & link.exe @linkArgs
    if ($LASTEXITCODE -ne 0) {
        throw 'The decoder plugin did not link.'
    }
} finally {
    Pop-Location
}

$runtimeDirectories = [ordered]@{
    'bin' = $runtimeBin
    'lib/gstreamer-1.0' = $runtimePlugins
    'libexec/gstreamer-1.0' = $runtimeHelpers
}
foreach ($relative in $runtimeDirectories.Keys) {
    Get-ChildItem -LiteralPath (Join-Path $sdk $relative) -File |
        Where-Object { $_.Extension -in '.dll', '.exe' -and $_.Name -ne 'gstd3d12.dll' } |
        Copy-Item -Destination $runtimeDirectories[$relative]
}

$scanner = Join-Path $runtimeHelpers 'gst-plugin-scanner.exe'
$inspect = Join-Path $runtimeBin 'gst-inspect-1.0.exe'
if (!(Test-Path -LiteralPath $scanner -PathType Leaf) -or !(Test-Path -LiteralPath $inspect -PathType Leaf)) {
    throw 'The GStreamer input must include gst-inspect and gst-plugin-scanner.'
}
$environment = @{
    PATH = "$runtimeBin;$env:PATH"
    GST_REGISTRY = (Join-Path $runtime '.registry.bin')
    GST_REGISTRY_UPDATE = 'yes'
    GST_PLUGIN_PATH = ''
    GST_PLUGIN_PATH_1_0 = ''
    GST_PLUGIN_SYSTEM_PATH = $runtimePlugins
    GST_PLUGIN_SYSTEM_PATH_1_0 = $runtimePlugins
    GST_PLUGIN_SCANNER = $scanner
    GST_PLUGIN_SCANNER_1_0 = $scanner
}
$savedEnvironment = @{}
try {
    foreach ($key in $environment.Keys) {
        $savedEnvironment[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
        [Environment]::SetEnvironmentVariable($key, $environment[$key], 'Process')
    }

    $version = & $inspect --version
    if ($LASTEXITCODE -ne 0 -or ($version -join "`n") -notmatch '(?m)^GStreamer 1\.26\.11\s*$') {
        throw 'The GStreamer runtime must be version 1.26.11.'
    }
    $details = & $inspect --plugin d3d12
    if ($LASTEXITCODE -ne 0) {
        throw "The candidate plugin did not register. Check adapter index $AdapterIndex and LUID $AdapterLuid."
    }
    $detailsText = $details -join "`n"
    if ($detailsText -notmatch '(?m)^\s*d3d12h264dec:' -or
        $detailsText -notmatch '(?m)^\s*d3d12av1dec:' -or
        $detailsText -notmatch '(?m)^\s*2 features:\s*$' -or
        !(Test-Path -LiteralPath $environment.GST_REGISTRY -PathType Leaf)) {
        throw 'The selected adapter must expose both decoder factories in the local registry.'
    }
    $details
} finally {
    foreach ($key in $savedEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($key, $savedEnvironment[$key], 'Process')
    }
}

Get-FileHash -LiteralPath $pluginDll -Algorithm SHA256
Write-Output "Benchmark runtime: $runtime"
