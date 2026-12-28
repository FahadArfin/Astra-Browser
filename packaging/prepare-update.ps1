#requires -Version 7.3
[CmdletBinding(SupportsShouldProcess, ConfirmImpact = 'High')]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('\A(0|[1-9][0-9]{0,4})(\.(0|[1-9][0-9]{0,4})){2}\z')]
    [string]$CurrentVersion,

    [Parameter(Mandatory)]
    [ValidatePattern('\A(0|[1-9][0-9]{0,4})(\.(0|[1-9][0-9]{0,4})){2}\z')]
    [string]$Version,

    [Parameter(Mandatory)]
    [ValidateSet('Setup', 'Portable')]
    [string]$Package,

    [Parameter(Mandatory)]
    [ValidateNotNullOrEmpty()]
    [string]$Destination,

    [Parameter(Mandatory)]
    [ValidatePattern('\A[0-9a-fA-F]{64}\z')]
    [string]$PublisherCertificateSha256
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'release-manifest.ps1')

function Receive-UpdateBody(
    [Net.Http.HttpClient]$Client,
    [uri]$Uri,
    [IO.Stream]$Output,
    [long]$Limit,
    [switch]$Asset
) {
    $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(90))
    $response = $null
    $source = $null
    try {
        $headersOnly = [Net.Http.HttpCompletionOption]::ResponseHeadersRead
        $Client.DefaultRequestHeaders.Accept.Clear()
        $accept = if ($Asset) { 'application/octet-stream' } else { 'application/vnd.github+json' }
        $Client.DefaultRequestHeaders.Accept.ParseAdd($accept)
        $response = $Client.GetAsync($Uri, $headersOnly, $deadline.Token).GetAwaiter().GetResult()
        if ($Asset -and [int]$response.StatusCode -in 301, 302, 303, 307, 308) {
            $target = $response.Headers.Location
            if ($null -eq $target -or -not $target.IsAbsoluteUri -or
                $target.Scheme -cne 'https' -or $target.IdnHost -cne 'release-assets.githubusercontent.com' -or
                -not $target.IsDefaultPort -or $target.UserInfo -or $target.Fragment) {
                throw 'GitHub redirected the download outside its HTTPS release asset host.'
            }
            $response.Dispose()
            $response = $null
            $response = $Client.GetAsync($target, $headersOnly, $deadline.Token).GetAwaiter().GetResult()
        }
        if ([int]$response.StatusCode -ne 200) {
            throw "GitHub returned HTTP $([int]$response.StatusCode) while preparing the release."
        }
        if ($response.Content.Headers.ContentLength -gt $Limit) {
            throw 'The GitHub response exceeds the allowed size.'
        }
        $source = $response.Content.ReadAsStreamAsync($deadline.Token).GetAwaiter().GetResult()
        $buffer = [byte[]]::new(65536)
        $length = 0L
        while (($count = $source.ReadAsync($buffer, 0, $buffer.Length, $deadline.Token).GetAwaiter().GetResult()) -gt 0) {
            $length += $count
            if ($length -gt $Limit) {
                throw 'The GitHub response exceeds the allowed size.'
            }
            $Output.Write($buffer, 0, $count)
        }
        return $length
    }
    finally {
        if ($null -ne $source) { $source.Dispose() }
        if ($null -ne $response) { $response.Dispose() }
        $deadline.Dispose()
    }
}

function Get-UpdateAsset([object[]]$Assets, [string]$Name, [long]$Limit) {
    $matching = @($Assets | Where-Object { $_.name -ceq $Name })
    if ($matching.Count -ne 1) {
        throw "The latest release must have exactly one $Name asset."
    }
    $asset = $matching[0]
    if ($asset.state -cne 'uploaded' -or $asset.size -le 0 -or $asset.size -gt $Limit -or
        $asset.digest -cnotmatch '\Asha256:[0-9a-fA-F]{64}\z') {
        throw "GitHub has no usable size and SHA-256 digest for $Name."
    }
    return $asset
}

function Save-UpdateAsset(
    [Net.Http.HttpClient]$Client,
    [string]$DownloadRoot,
    [string]$StagingDirectory,
    [System.Collections.IDictionary]$Asset,
    [switch]$MarkInternetZone
) {
    $file = Join-Path $StagingDirectory $Asset.name
    $partial = "$file.download"
    $uri = "$DownloadRoot/$($Asset.name)"
    $output = [IO.File]::Open($partial, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    try {
        $length = Receive-UpdateBody $Client $uri $output $Asset.size -Asset
    }
    finally {
        $output.Dispose()
    }
    if ($length -ne $Asset.size -or
        (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash -ine $Asset.digest.Substring(7)) {
        throw "Size or SHA-256 mismatch for $($Asset.name)."
    }
    if ($MarkInternetZone) {
        $zone = "[ZoneTransfer]`r`nZoneId=3`r`nHostUrl=$uri`r`n"
        Set-Content -LiteralPath $partial -Stream Zone.Identifier -Value $zone -Encoding ascii -NoNewline -Confirm:$false
        if ((Get-Content -LiteralPath $partial -Stream Zone.Identifier -Raw) -cne $zone) {
            throw 'The download directory did not preserve the Internet security zone.'
        }
    }
    [IO.File]::Move($partial, $file)
}

if (-not $IsWindows) {
    throw 'Prepare Astra updates on Windows so the Internet security zone can be recorded.'
}
if ([version]$Version -le [version]$CurrentVersion) {
    throw 'The requested update must be newer than the installed Astra version.'
}

$directory = Get-Item -LiteralPath $Destination
if ($directory -isnot [IO.DirectoryInfo] -or $directory.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
    throw 'Choose an existing local download directory you control.'
}
$drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($directory.FullName))
if ($drive.DriveType -notin 'Fixed', 'Removable') {
    throw 'Choose a local drive that preserves Windows Internet security zone information.'
}
$suffix = if ($Package -eq 'Setup') { 'Setup.exe' } else { 'portable.zip' }
$fileName = "Astra-Browser-$Version-win-x64-$suffix"
$finalDirectory = Join-Path $directory.FullName "Astra-$Version-$Package-verified"
if (Test-Path -LiteralPath $finalDirectory) {
    throw "The output already exists at $finalDirectory."
}
if (-not $PSCmdlet.ShouldProcess($finalDirectory, "Download and verify $fileName from GitHub")) {
    return
}

$repository = 'FahadArfin/Astra-Browser'
$releasePage = "https://github.com/$repository/releases/tag/v$Version"
$downloadRoot = "https://github.com/$repository/releases/download/v$Version"
$handler = [Net.Http.HttpClientHandler]::new()
$handler.AllowAutoRedirect = $false
$handler.UseCookies = $false
$handler.UseDefaultCredentials = $false
$handler.ClientCertificateOptions = [Net.Http.ClientCertificateOption]::Manual
$client = [Net.Http.HttpClient]::new($handler)
$stagingDirectory = $null
try {
    $client.DefaultRequestHeaders.UserAgent.ParseAdd('Astra-Update-Preparation')
    $buffer = [IO.MemoryStream]::new()
    try {
        $null = Receive-UpdateBody $client "https://api.github.com/repos/$repository/releases/latest" $buffer (256KB)
        $release = [Text.Encoding]::UTF8.GetString($buffer.ToArray()) | ConvertFrom-Json -AsHashtable
    }
    finally {
        $buffer.Dispose()
    }
    if ($release.draft -ne $false -or $release.prerelease -ne $false -or $release.tag_name -cne "v$Version") {
        throw 'The latest stable release differs from the reviewed version. Check for updates again.'
    }

    $signature = Get-UpdateAsset $release.assets 'SHA256SUMS.p7s' (64KB)
    $manifest = Get-UpdateAsset $release.assets 'SHA256SUMS' 2048
    $artifact = Get-UpdateAsset $release.assets $fileName (128MB)

    $stagingPath = Join-Path $directory.FullName ('.astra-update-' + [guid]::NewGuid().ToString('N'))
    if (Test-Path -LiteralPath $stagingPath) {
        throw 'The staging directory already exists. Start the operation again.'
    }
    $stagingDirectory = [IO.Directory]::CreateDirectory($stagingPath).FullName
    Save-UpdateAsset $client $downloadRoot $stagingDirectory $manifest
    Save-UpdateAsset $client $downloadRoot $stagingDirectory $signature
    $signedHashes = Get-SignedReleaseHashes $stagingDirectory $Version $PublisherCertificateSha256
    if ($signedHashes[$fileName] -ine $artifact.digest.Substring(7)) {
        throw 'GitHub and the signed manifest disagree on the package SHA-256.'
    }
    Save-UpdateAsset $client $downloadRoot $stagingDirectory $artifact -MarkInternetZone

    $receipt = @"
Astra update prepared for manual installation

Previous version    $CurrentVersion
New version         $Version
Release page        $releasePage
Package             $fileName
SHA-256             $($signedHashes[$fileName])
Publisher SHA-256   $($PublisherCertificateSha256.ToUpperInvariant())
Verified UTC        $([DateTimeOffset]::UtcNow.ToString('u'))

Save work and close all Astra windows before installing. Keep the previous
verified package and make a private backup of the closed profile. Regular
profiles default to %LOCALAPPDATA%\Astra. Portable profiles are beside the
application. Back up your custom data directory if you used --data-dir.

For a portable update, extract into a fresh folder so the previous
installation remains available. If the new package includes the copy helper,
run this command from the new folder in PowerShell 7.3 or later:

    .\copy-portable-profile.ps1 -SourceProfile 'C:\Astra-old\profile'

Use the actual path to your closed profile or its private backup. If the
helper is missing or blocked, use File Explorer to copy the closed profile
folder beside the new astra.exe as profile. Wait for the copy to complete
before opening the portable launcher. To roll back, close the newer Astra.
Preserve its changed data
separately and use the previous verified build with a copy of the pre-update
profile. An older build might not read a profile touched by a newer version.
Session recovery is not a full backup.

If the package has been moved or edited, use the trusted verify-release.ps1
script with both signed metadata files and the independently trusted
fingerprint before opening it. Follow Windows reputation prompts.
"@
    [IO.File]::WriteAllText((Join-Path $stagingDirectory 'UPDATE-PREPARATION.txt'), $receipt)
    [IO.Directory]::Move($stagingDirectory, $finalDirectory)
    $stagingDirectory = $null
    Write-Host "Verified $fileName. The package and rollback instructions are in $finalDirectory."
}
finally {
    $client.Dispose()
    if ($null -ne $stagingDirectory) {
        foreach ($name in 'SHA256SUMS', 'SHA256SUMS.p7s', $fileName, 'UPDATE-PREPARATION.txt') {
            [IO.File]::Delete((Join-Path $stagingDirectory $name))
            [IO.File]::Delete((Join-Path $stagingDirectory "$name.download"))
        }
        if ([IO.Directory]::Exists($stagingDirectory)) {
            [IO.Directory]::Delete($stagingDirectory)
        }
    }
}
