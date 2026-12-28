[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$DistDir,

    [Parameter(Mandatory)]
    [ValidatePattern('^(0|[1-9][0-9]{0,4})(\.(0|[1-9][0-9]{0,4})){2}$')]
    [string]$Version,

    [Parameter(Mandatory)]
    [ValidatePattern('^[0-9a-fA-F]{64}$')]
    [string]$PublisherCertificateSha256
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot 'release-manifest.ps1')
$distribution = (Resolve-Path -LiteralPath $DistDir).ProviderPath
Confirm-SignedReleaseDistribution $distribution $Version $PublisherCertificateSha256
Write-Host "Verified Astra $Version release files and publisher signature in $distribution"
