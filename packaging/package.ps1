[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$ExePath,

    [string]$OutputDir = (Join-Path $PSScriptRoot '..\dist'),

    [ValidatePattern('^\d{1,5}\.\d{1,5}\.\d{1,5}$')]
    [string]$Version,

    [string]$MakensisPath,

    [Security.Cryptography.X509Certificates.X509Certificate2]$ManifestSigner,

    # Required with MakensisPath. Include notices for the compiler's redistributable installer components.
    [string]$MakensisNoticesPath
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'release-manifest.ps1')

# Keep output names and installer metadata aligned with the Rust package.
$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\crates\app\Cargo.toml') -Raw
if ($manifest -notmatch '(?m)^version\s*=\s*"(\d{1,5}\.\d{1,5}\.\d{1,5})"\s*$') {
    throw 'The Astra application version is missing or not a release version.'
}
$manifestVersion = $Matches[1]
if ($Version -and $Version -ne $manifestVersion) {
    throw "Package version $Version does not match application version $manifestVersion."
}
$Version = $manifestVersion

if ([bool]$MakensisPath -ne [bool]$MakensisNoticesPath) {
    throw 'Specify MakensisPath and MakensisNoticesPath together, or omit both to use the pinned compiler.'
}
if ($MakensisPath) {
    $noticesPath = (Resolve-Path -LiteralPath $MakensisNoticesPath).Path
    $noticeEncoding = [Text.UTF8Encoding]::new($false, $true)
    $noticeBytes = Read-ReleaseMetadata $noticesPath (4MB)
    $compilerNotices = $noticeEncoding.GetString($noticeBytes).TrimStart([char]0xFEFF)
    if ([string]::IsNullOrWhiteSpace($compilerNotices)) {
        throw 'MakensisNoticesPath must contain the UTF-8 notices for the custom compiler distribution.'
    }
}

function Assert-X64Executable([string]$Path) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.BaseStream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5A4D) {
            throw "Expected a Windows x64 executable at $Path."
        }
        $reader.BaseStream.Position = 60
        $peOffset = $reader.ReadUInt32()
        if ($peOffset -lt 64 -or ([long]$peOffset + 24) -gt $reader.BaseStream.Length) {
            throw "Invalid PE header in $Path."
        }
        $reader.BaseStream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected an x64 PE image at $Path."
        }
        $reader.BaseStream.Position = [long]$peOffset + 22
        if (($reader.ReadUInt16() -band 0x2002) -ne 0x0002) {
            throw "Expected an executable image at $Path."
        }
    }
    finally {
        $reader.Dispose()
    }
}

function Assert-AstraExecutable([string]$Path, [string]$ExpectedVersion) {
    Assert-X64Executable $Path

    $metadata = [Diagnostics.FileVersionInfo]::GetVersionInfo($Path)
    if ($metadata.ProductName -cne 'Astra Browser' -or $metadata.OriginalFilename -cne 'astra.exe') {
        throw "Expected Astra Browser version metadata in $Path. Rebuild astra.exe from this checkout."
    }

    $expected = [version]"$ExpectedVersion.0"
    $fileVersion = [version]::new(
        $metadata.FileMajorPart, $metadata.FileMinorPart, $metadata.FileBuildPart, $metadata.FilePrivatePart
    )
    $productVersion = [version]::new(
        $metadata.ProductMajorPart, $metadata.ProductMinorPart, $metadata.ProductBuildPart, $metadata.ProductPrivatePart
    )
    if ($fileVersion -ne $expected -or $productVersion -ne $expected -or
        $metadata.FileVersion -cne $ExpectedVersion -or $metadata.ProductVersion -cne $ExpectedVersion) {
        throw "Expected Astra Browser $ExpectedVersion in $Path. Found file version '$($metadata.FileVersion)' ($fileVersion) and product version '$($metadata.ProductVersion)' ($productVersion)."
    }
}

function Copy-PackageFile([string]$SourcePath, [string]$DestinationPath) {
    if (-not (Test-Path -LiteralPath $SourcePath -PathType Leaf)) {
        throw "Required package file is missing: $SourcePath"
    }
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($DestinationPath)) | Out-Null
    [IO.File]::Copy($SourcePath, $DestinationPath, $true)
}

function Get-PackagingCompiler([string]$StagePath, [string]$CachePath) {
    $nsisVersion = '3.13'
    # SHA-256 published on the NSIS SourceForge download page.
    $nsisSha256 = 'BA63DFFC4410EE89193E1CB5A41989991BD77C61068DA17E3156D136B7B0B3D8'
    $archiveName = "nsis-$nsisVersion.zip"
    $cachedArchive = Join-Path $CachePath $archiveName
    $verifiedArchive = Join-Path $StagePath $archiveName
    if (Test-Path -LiteralPath $cachedArchive -PathType Leaf) {
        Copy-PackageFile $cachedArchive $verifiedArchive
    }
    else {
        $downloadUrl = "https://downloads.sourceforge.net/project/nsis/NSIS%203/$nsisVersion/$archiveName"
        & curl.exe --fail --silent --show-error --location --max-time 90 `
            --proto '=https' --proto-redir '=https' --output $verifiedArchive $downloadUrl
        if ($LASTEXITCODE -ne 0) {
            throw "Could not download the NSIS $nsisVersion compiler archive."
        }
    }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $verifiedArchive).Hash -ne $nsisSha256) {
        throw "NSIS $nsisVersion archive failed SHA-256 verification. Check the archive at $cachedArchive."
    }
    if (-not (Test-Path -LiteralPath $cachedArchive -PathType Leaf)) {
        Copy-PackageFile $verifiedArchive $cachedArchive
    }
    $compilerDir = Join-Path $StagePath 'compiler'
    Expand-Archive -LiteralPath $verifiedArchive -DestinationPath $compilerDir
    return (Join-Path $compilerDir "nsis-$nsisVersion\makensis.exe")
}

function Write-PortableZip([string]$ZipPath, [hashtable]$PackageFiles) {
    $archive = [IO.Compression.ZipFile]::Open($ZipPath, [IO.Compression.ZipArchiveMode]::Create)
    $timestamp = [DateTimeOffset]::new(2000, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
    try {
        foreach ($name in ($PackageFiles.Keys | Sort-Object)) {
            $entry = $archive.CreateEntry($name, [IO.Compression.CompressionLevel]::Optimal)
            $entry.LastWriteTime = $timestamp
            $zipStream = $entry.Open()
            try {
                $source = [IO.File]::OpenRead($PackageFiles[$name])
                try {
                    $source.CopyTo($zipStream)
                }
                finally {
                    $source.Dispose()
                }
            }
            finally {
                $zipStream.Dispose()
            }
        }
    }
    finally {
        $archive.Dispose()
    }

    $archive = [IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        if ($archive.Entries.Count -ne $PackageFiles.Count) {
            throw "Unexpected file count in $ZipPath."
        }
        foreach ($name in $PackageFiles.Keys) {
            $entry = $archive.GetEntry($name)
            if ($null -eq $entry) {
                throw "Portable ZIP is missing $name."
            }
            $stream = $entry.Open()
            try {
                $actual = (Get-FileHash -Algorithm SHA256 -InputStream $stream).Hash
                $expected = (Get-FileHash -Algorithm SHA256 -LiteralPath $PackageFiles[$name]).Hash
                if ($actual -ne $expected) {
                    throw "Portable ZIP contains an unexpected copy of $name."
                }
            }
            finally {
                $stream.Dispose()
            }
        }
    }
    finally {
        $archive.Dispose()
    }
}

if ($Version.Split('.') | Where-Object { [int]$_ -gt 65535 }) {
    throw 'Version components must fit in a Windows file version.'
}

$sourceExe = (Resolve-Path -LiteralPath $ExePath).Path
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
$publishedSignature = Join-Path $destination 'SHA256SUMS.p7s'
if ($null -eq $ManifestSigner -and (Test-Path -LiteralPath $publishedSignature)) {
    throw 'Choose a separate output directory for packages without a publisher signature.'
}
$cacheRoot = Join-Path $repoRoot '.local\packaging'
$stageName = 'build-' + [Guid]::NewGuid().ToString('N')
$stage = Join-Path $cacheRoot $stageName
$payload = Join-Path $stage 'payload'
$artifacts = Join-Path $stage 'artifacts'
[IO.Directory]::CreateDirectory($artifacts) | Out-Null

try {
    $packageFiles = @{
        'astra.exe' = $sourceExe
        'astra.ico' = Join-Path $repoRoot 'assets\astra.ico'
        'Prepare Astra Sandbox.ps1' = Join-Path $PSScriptRoot 'Prepare Astra Sandbox.ps1'
        'QUICKSTART.txt' = Join-Path $PSScriptRoot 'QUICKSTART.txt'
        'README.md' = Join-Path $repoRoot 'README.md'
        'SECURITY.md' = Join-Path $repoRoot 'SECURITY.md'
        'KNOWN_LIMITATIONS.md' = Join-Path $repoRoot 'KNOWN_LIMITATIONS.md'
        'GPU_VIDEO.md' = Join-Path $repoRoot 'GPU_VIDEO.md'
        'THIRD_PARTY_NOTICES.txt' = Join-Path $repoRoot 'THIRD_PARTY_NOTICES.txt'
    }
    $companionPath = Join-Path $repoRoot 'extensions\companion'
    $extensionFiles = @('manifest.json', 'background.js', 'export.html', 'export.css', 'export.js', 'export-session.js')
    if (Test-Path -LiteralPath (Join-Path $companionPath 'README.md') -PathType Leaf) {
        $extensionFiles += 'README.md'
    }
    foreach ($name in $extensionFiles) {
        $packageFiles["extensions/companion/$name"] = Join-Path $companionPath $name
    }
    $icons = @(Get-ChildItem -LiteralPath (Join-Path $companionPath 'icons') -Filter '*.png' -File)
    if ($icons.Count -eq 0) {
        throw 'No extension icons were found in extensions\companion\icons.'
    }
    foreach ($icon in $icons) {
        if ($icon.Name -notmatch '^[a-zA-Z0-9_.-]+\.png$') {
            throw "Unsupported extension icon filename: $($icon.Name)"
        }
        $packageFiles["extensions/companion/icons/$($icon.Name)"] = $icon.FullName
    }

    $uninstallCommands = foreach ($name in ($packageFiles.Keys | Sort-Object)) {
        $stagedFile = Join-Path $payload $name
        Copy-PackageFile $packageFiles[$name] $stagedFile
        $packageFiles[$name] = $stagedFile
        if ($name -ne 'astra.exe') {
            'Delete "$INSTDIR\{0}"' -f $name.Replace('/', '\')
        }
    }
    Assert-AstraExecutable $packageFiles['astra.exe'] $Version
    Set-Content -LiteralPath (Join-Path $stage 'payload-uninstall.nsh') -Value $uninstallCommands -Encoding Ascii
    Copy-PackageFile (Join-Path $PSScriptRoot 'installer.nsi') (Join-Path $stage 'installer.nsi')

    $compiler = if ($MakensisPath) {
        (Resolve-Path -LiteralPath $MakensisPath).Path
    }
    else {
        Get-PackagingCompiler $stage $cacheRoot
    }
    if ($MakensisPath) {
        $compilerHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $compiler).Hash.ToLowerInvariant()
        # The compiler digest identifies makensis.exe. The supplied notices cover
        # redistributable components such as installer stubs and plugins.
        $overrideNotice = @"

Custom NSIS compiler used for this Setup
---------------------------------------

Compiler executable SHA-256: $compilerHash

$compilerNotices
"@
        [IO.File]::AppendAllText($packageFiles['THIRD_PARTY_NOTICES.txt'], $overrideNotice, $noticeEncoding)
    }
    Push-Location -LiteralPath $stage
    try {
        & $compiler '/V3' '/WX' "/DASTRA_VERSION=$Version" 'installer.nsi'
        if ($LASTEXITCODE -ne 0) {
            throw "NSIS returned exit code $LASTEXITCODE."
        }
    }
    finally {
        Pop-Location
    }
    if ($MakensisPath -and (Get-FileHash -Algorithm SHA256 -LiteralPath $compiler).Hash -ne $compilerHash) {
        throw 'The custom NSIS compiler changed while building Setup.'
    }

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zipName = "Astra-Browser-$Version-win-x64-portable.zip"
    $packageFiles['Launch Astra Portable.cmd'] = Join-Path $PSScriptRoot 'Launch Astra Portable.cmd'
    $packageFiles['copy-portable-profile.ps1'] = Join-Path $PSScriptRoot 'copy-portable-profile.ps1'
    Write-PortableZip (Join-Path $artifacts $zipName) $packageFiles
    Copy-PackageFile $packageFiles['astra.exe'] (Join-Path $artifacts 'astra.exe')

    Copy-PackageFile $packageFiles['THIRD_PARTY_NOTICES.txt'] (Join-Path $artifacts 'THIRD_PARTY_NOTICES.txt')
    $releaseFiles = @(Get-ReleaseFileNames $Version)
    $releaseHashes = @{}
    $manifestLines = foreach ($name in $releaseFiles) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $artifacts $name)).Hash.ToLowerInvariant()
        $releaseHashes[$name] = $hash
        "$hash  $name"
    }
    $manifestPath = Join-Path $artifacts 'SHA256SUMS'
    Set-Content -LiteralPath $manifestPath -Value $manifestLines -Encoding Ascii
    if ($null -ne $ManifestSigner) {
        $signature = Join-Path $artifacts 'SHA256SUMS.p7s'
        $fingerprint = Get-ReleaseCertificateFingerprint $ManifestSigner
        Write-ReleaseManifestSignature $manifestPath $signature $ManifestSigner
        Confirm-SignedReleaseDistribution $artifacts $Version $fingerprint
    }

    foreach ($name in $releaseFiles) {
        $publishedPath = Join-Path $destination $name
        Copy-PackageFile (Join-Path $artifacts $name) $publishedPath
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $publishedPath).Hash -ne $releaseHashes[$name]) {
            throw "Final SHA-256 verification failed for $publishedPath."
        }
    }
    Copy-PackageFile $manifestPath (Join-Path $destination 'SHA256SUMS')
    if ($null -ne $ManifestSigner) {
        Copy-PackageFile $signature $publishedSignature
        Confirm-SignedReleaseDistribution $destination $Version $fingerprint
        Write-Host "Publisher certificate SHA-256: $fingerprint"
    }
    Write-Host "Verified release files in $destination"
}
finally {
    $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
    if ([IO.Path]::GetDirectoryName($resolvedStage) -ieq $cacheRoot -and
        [IO.Path]::GetFileName($resolvedStage) -eq $stageName) {
        Remove-Item -LiteralPath $resolvedStage -Recurse -Force
    }
}
