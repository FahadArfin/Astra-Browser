#requires -Version 7.3
[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory)]
    [ValidateNotNullOrEmpty()]
    [string]$SourceProfile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Assert-PlainItem([IO.FileSystemInfo]$Item) {
    $Item.Refresh()
    if (-not $Item.Exists -or $Item.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw "A profile copy requires local files and folders without redirects: $($Item.FullName)"
    }
}

function Get-LocalDirectory([string]$Path) {
    $resolved = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    $directory = [IO.DirectoryInfo]::new($resolved)
    $drive = [IO.DriveInfo]::new($directory.Root.FullName)
    if ($drive.DriveType -notin 'Fixed', 'Removable') {
        throw 'Choose an existing directory on a local drive.'
    }
    for ($parent = $directory; $null -ne $parent; $parent = $parent.Parent) {
        Assert-PlainItem $parent
    }
    return $directory
}

function Assert-Marker([IO.DirectoryInfo]$Directory, [string]$Name) {
    $marker = [IO.FileInfo]::new((Join-Path $Directory.FullName $Name))
    Assert-PlainItem $marker
    if ($marker.Length -ne 0) {
        throw "The Astra profile marker is invalid: $($marker.FullName)"
    }
}

function Copy-ProfileFile([IO.FileInfo]$Source, [string]$Target) {
    Assert-PlainItem $Source
    $guard = $Source.Open([IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        $copiedFiles.Add($Target)
        # Preserve Windows file metadata, including encryption where present.
        [IO.File]::Copy($Source.FullName, $Target, $false)
    }
    finally {
        $guard.Dispose()
    }
}

function Copy-ProfileDirectory([IO.DirectoryInfo]$Source, [string]$Target, [switch]$ProfileRoot) {
    Assert-PlainItem $Source
    $null = [IO.Directory]::CreateDirectory($Target)
    $copiedDirectories.Add($Target)
    foreach ($item in $Source.EnumerateFileSystemInfos()) {
        if ($ProfileRoot -and $item.Name -ieq 'session.lock') {
            continue
        }
        $child = Join-Path $Target $item.Name
        if ($item -is [IO.DirectoryInfo]) {
            Copy-ProfileDirectory $item $child
        }
        else {
            Copy-ProfileFile $item $child
        }
    }
}

if (-not $IsWindows) {
    throw 'Run this script on Windows.'
}
$source = Get-LocalDirectory $SourceProfile
Assert-Marker $source '.astra-data-v1'
$profiles = [IO.DirectoryInfo]::new((Join-Path $source.FullName 'profiles'))
Assert-PlainItem $profiles
$package = Get-LocalDirectory $PSScriptRoot
foreach ($name in 'astra.exe', 'Launch Astra Portable.cmd') {
    Assert-PlainItem ([IO.FileInfo]::new((Join-Path $package.FullName $name)))
}
for ($parent = $package; $null -ne $parent; $parent = $parent.Parent) {
    if (Test-Path -LiteralPath (Join-Path $parent.FullName '.astra-data-v1')) {
        throw 'Extract the new package outside any existing Astra data folder.'
    }
    if ($null -eq $parent.Parent) {
        continue
    }
    if ($parent.Name -ieq 'User Data' -or $parent.Name -match '[. ]$|:') {
        throw 'Extract the new package outside other browsers and use ordinary folder names.'
    }
    foreach ($name in 'Local State', 'Preferences', 'profiles.ini', 'prefs.js') {
        if (Test-Path -LiteralPath (Join-Path $parent.FullName $name)) {
            throw 'Extract the new package outside other browsers.'
        }
    }
}
$destination = Join-Path $package.FullName 'profile'
if (Test-Path -LiteralPath $destination) {
    throw 'The destination profile already exists. Extract a fresh portable package.'
}
$regularProfiles = @($profiles.EnumerateFileSystemInfos() | Where-Object { $_.Name -inotlike '.import-*' })
if ($regularProfiles.Count -eq 0) {
    throw 'The source does not contain a regular Astra profile.'
}
foreach ($namedProfile in $regularProfiles) {
    if ($namedProfile -isnot [IO.DirectoryInfo]) {
        throw 'The source contains an unexpected entry in its profiles folder.'
    }
    Assert-PlainItem $namedProfile
    Assert-Marker $namedProfile '.astra-profile-v1'
    Assert-PlainItem ([IO.DirectoryInfo]::new((Join-Path $namedProfile.FullName 'WebView2')))
}
if (-not $PSCmdlet.ShouldProcess($destination, 'Copy the closed Astra regular profiles')) {
    return
}

$locks = [System.Collections.Generic.List[IO.FileStream]]::new()
$missingLocks = [System.Collections.Generic.List[string]]::new()
$copiedDirectories = [System.Collections.Generic.List[string]]::new()
$copiedFiles = [System.Collections.Generic.List[string]]::new()
$staging = Join-Path $package.FullName ('.astra-profile-copy-' + [guid]::NewGuid().ToString('N'))
$published = $false
try {
    foreach ($namedProfile in $regularProfiles) {
        $path = Join-Path $namedProfile.FullName 'session.lock'
        try {
            $null = [IO.File]::GetAttributes($path)
        }
        catch [IO.FileNotFoundException] {
            # Astra can create a named profile before it first opens the store.
            $missingLocks.Add($path)
            continue
        }
        $lock = [IO.FileInfo]::new($path)
        Assert-PlainItem $lock
        try {
            $locks.Add($lock.Open([IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None))
        }
        catch [IO.IOException] {
            throw "Could not reserve the source profile '$($namedProfile.Name)'. Close all Astra windows and try again."
        }
    }

    if (Test-Path -LiteralPath $staging) {
        throw 'The staging directory already exists. Start the operation again.'
    }
    $null = [IO.Directory]::CreateDirectory($staging)
    $copiedDirectories.Add($staging)
    Copy-ProfileFile ([IO.FileInfo]::new((Join-Path $source.FullName '.astra-data-v1'))) (Join-Path $staging '.astra-data-v1')
    $stagedProfiles = Join-Path $staging 'profiles'
    $null = [IO.Directory]::CreateDirectory($stagedProfiles)
    $copiedDirectories.Add($stagedProfiles)
    foreach ($namedProfile in $regularProfiles) {
        Copy-ProfileDirectory $namedProfile (Join-Path $stagedProfiles $namedProfile.Name) -ProfileRoot
    }
    foreach ($path in $missingLocks) {
        if (Test-Path -LiteralPath $path) {
            throw 'Astra opened a source profile during the copy. Close all Astra windows and try again.'
        }
    }

    $copiedNames = $regularProfiles.Name
    foreach ($item in $profiles.EnumerateFileSystemInfos()) {
        if ($item.Name -inotlike '.import-*' -and $item.Name -cnotin $copiedNames) {
            throw 'A profile appeared in the source during the copy. Close all Astra windows and try again.'
        }
    }

    # Sibling rename publishes the complete tree and fails if Astra has already initialized it.
    [IO.Directory]::Move($staging, $destination)
    $published = $true
    Write-Host 'Copied the regular profiles. You can now open Launch Astra Portable.cmd.'
}
finally {
    foreach ($lock in $locks) {
        $lock.Dispose()
    }
    if (-not $published) {
        try {
            foreach ($path in $copiedFiles) {
                if ([IO.File]::Exists($path)) {
                    $attributes = [IO.File]::GetAttributes($path)
                    if ($attributes.HasFlag([IO.FileAttributes]::ReadOnly)) {
                        [IO.File]::SetAttributes($path, ($attributes -band (-bnot [IO.FileAttributes]::ReadOnly)))
                    }
                    [IO.File]::Delete($path)
                }
            }
            for ($index = $copiedDirectories.Count - 1; $index -ge 0; $index--) {
                [IO.Directory]::Delete($copiedDirectories[$index])
            }
        }
        catch {
            Write-Warning "An incomplete private copy remains at $staging."
        }
    }
}
