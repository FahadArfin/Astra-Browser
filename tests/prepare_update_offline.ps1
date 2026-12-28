#requires -Version 7.3
param(
    [Parameter(Mandatory)]
    [string]$OutputRoot,

    [string]$PackagingDirectory = (Join-Path $PSScriptRoot '..\packaging')
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

class AstraUpdateFixtureHandler : System.Net.Http.HttpMessageHandler {
    [bool]$AllowAutoRedirect
    [bool]$UseCookies
    [bool]$UseDefaultCredentials
    [System.Net.Http.ClientCertificateOption]$ClientCertificateOptions
    [hashtable]$Bodies = @{}
    [System.Collections.Generic.List[string]]$Requests = [System.Collections.Generic.List[string]]::new()

    [System.Threading.Tasks.Task[System.Net.Http.HttpResponseMessage]] SendAsync(
        [System.Net.Http.HttpRequestMessage]$Request,
        [System.Threading.CancellationToken]$Cancellation
    ) {
        $uri = $Request.RequestUri.AbsoluteUri
        $this.Requests.Add($uri)
        if ($Request.Method -ne [System.Net.Http.HttpMethod]::Get -or -not $this.Bodies.ContainsKey($uri)) {
            throw "Unexpected fixture request: $($Request.Method) $uri"
        }
        $response = [System.Net.Http.HttpResponseMessage]::new([System.Net.HttpStatusCode]::OK)
        $response.Content = [System.Net.Http.ByteArrayContent]::new([byte[]]$this.Bodies[$uri])
        return [System.Threading.Tasks.Task[System.Net.Http.HttpResponseMessage]]::FromResult($response)
    }
}

function New-OfflinePreparationScript([string]$Source, [string]$Destination) {
    $tokens = $null
    $parseErrors = $null
    $script = [IO.File]::ReadAllText($Source)
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($script, $Source, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count -ne 0) {
        throw "Preparation script has parse errors: $($parseErrors -join ', ')"
    }
    # Replace the HTTP handler so the real preparation logic uses only fixture responses.
    $assignment = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
            $node.Extent.Text -ceq '$handler = [Net.Http.HttpClientHandler]::new()'
    }, $true))
    if ($assignment.Count -ne 1) {
        throw 'Update the fixture transport hook before running the preparation script offline.'
    }
    $extent = $assignment[0].Extent
    $instrumented = $script.Remove($extent.StartOffset, $extent.EndOffset - $extent.StartOffset).
        Insert($extent.StartOffset, '$handler = $fixtureHandler')
    [IO.File]::WriteAllText($Destination, $instrumented)
}

function Expect-Rejection([scriptblock]$Action, [string]$ExpectedMessage) {
    try {
        & $Action
    }
    catch {
        if (-not $_.Exception.Message.Contains($ExpectedMessage, [StringComparison]::Ordinal)) {
            throw
        }
        return
    }
    throw "Preparation accepted a fixture that should fail: $ExpectedMessage"
}

function New-AssetMetadata([string]$Name, [byte[]]$Bytes) {
    $sha256 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
    return @{
        name = $Name
        state = 'uploaded'
        size = $Bytes.Length
        digest = "sha256:$sha256"
    }
}

function Test-Preparation(
    [string]$Name,
    [string]$Package,
    [string]$Pin,
    [byte[]]$ManifestBytes,
    [byte[]]$DownloadedPackage,
    [byte[]]$PackageMetadataBytes,
    [string]$ExpectedError,
    [bool]$ExpectPackageRequest
) {
    $testDestination = [IO.Directory]::CreateDirectory((Join-Path $testRoot $Name)).FullName
    $packageName = $packageNames[$Package]
    $finalName = "Astra-$version-$Package-verified"
    $release = @{
        draft = $false
        prerelease = $false
        tag_name = "v$version"
        assets = @(
            (New-AssetMetadata 'SHA256SUMS' $ManifestBytes)
            (New-AssetMetadata 'SHA256SUMS.p7s' $signatureBytes)
            (New-AssetMetadata $packageName $PackageMetadataBytes)
        )
    }
    $fixtureHandler = [AstraUpdateFixtureHandler]::new()
    $fixtureHandler.Bodies[$releaseApi] = [Text.Encoding]::UTF8.GetBytes(($release | ConvertTo-Json -Depth 4 -Compress))
    $fixtureHandler.Bodies["$downloadRoot/SHA256SUMS"] = $ManifestBytes
    $fixtureHandler.Bodies["$downloadRoot/SHA256SUMS.p7s"] = $signatureBytes
    if ($ExpectPackageRequest) {
        $fixtureHandler.Bodies["$downloadRoot/$packageName"] = $DownloadedPackage
    }
    $arguments = @{
        CurrentVersion = $previousVersion
        Version = $version
        Package = $Package
        Destination = $testDestination
        PublisherCertificateSha256 = $Pin
        Confirm = $false
    }
    try {
        if ($ExpectedError) {
            Expect-Rejection { & $prepare @arguments } $ExpectedError
        }
        else {
            & $prepare @arguments
        }
    }
    finally {
        $fixtureHandler.Dispose()
    }
    $expectedRequests = @($releaseApi, "$downloadRoot/SHA256SUMS", "$downloadRoot/SHA256SUMS.p7s")
    if ($ExpectPackageRequest) {
        $expectedRequests += "$downloadRoot/$packageName"
    }
    if (($fixtureHandler.Requests -join '|') -cne ($expectedRequests -join '|')) {
        throw "Unexpected request sequence for $Name. Received $($fixtureHandler.Requests -join ', ')."
    }
    $outputs = @(Get-ChildItem -LiteralPath $testDestination -Force)
    if ($ExpectedError) {
        if ($outputs.Count -ne 0) {
            throw "A rejected preparation left output in $testDestination."
        }
        return
    }
    if ($outputs.Count -ne 1 -or -not $outputs[0].PSIsContainer -or $outputs[0].Name -cne $finalName) {
        throw "Unexpected output directory for $Name."
    }
    $final = $outputs[0].FullName
    $expectedFiles = @('SHA256SUMS', 'SHA256SUMS.p7s', 'UPDATE-PREPARATION.txt', $packageName)
    $files = @(Get-ChildItem -LiteralPath $final -Force | Select-Object -ExpandProperty Name)
    if ((($files | Sort-Object) -join '|') -cne (($expectedFiles | Sort-Object) -join '|')) {
        throw "Unexpected files in $final."
    }
    $packagePath = Join-Path $final $packageName
    $signedHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($PackageMetadataBytes))
    if ((Get-FileHash -LiteralPath $packagePath -Algorithm SHA256).Hash -cne $signedHash) {
        throw "Prepared file hash differs from the signed hash for $packageName."
    }
    foreach ($file in 'SHA256SUMS', 'SHA256SUMS.p7s') {
        $originalHash = (Get-FileHash -LiteralPath (Join-Path $dist $file) -Algorithm SHA256).Hash
        if ((Get-FileHash -LiteralPath (Join-Path $final $file) -Algorithm SHA256).Hash -cne $originalHash) {
            throw "Prepared $file differs from the signed fixture metadata."
        }
    }
    $zone = Get-Content -LiteralPath $packagePath -Stream Zone.Identifier -Raw
    $expectedZone = "[ZoneTransfer]`r`nZoneId=3`r`nHostUrl=$downloadRoot/$packageName`r`n"
    if ($zone -cne $expectedZone) {
        throw "Prepared package has an unexpected Internet security zone for $Name."
    }
    $receipt = Get-Content -LiteralPath (Join-Path $final 'UPDATE-PREPARATION.txt') -Raw
    foreach ($detail in $previousVersion, $version, $releasePage, $packageName, $signedHash, $Pin.ToUpperInvariant(), 'roll back') {
        if (-not $receipt.Contains($detail, [StringComparison]::Ordinal)) {
            throw "Preparation receipt omitted an expected detail: $detail"
        }
    }
}

if (-not $IsWindows) {
    throw 'Run this fixture on Windows on a drive that supports Zone.Identifier streams.'
}
$root = (Resolve-Path -LiteralPath $OutputRoot).ProviderPath
$testRoot = [IO.Directory]::CreateDirectory((Join-Path $root ('prepare-update-fixture-' + [Guid]::NewGuid().ToString('N')))).FullName
$manifestHelper = Join-Path $PackagingDirectory 'release-manifest.ps1'
Copy-Item -LiteralPath $manifestHelper -Destination $testRoot
. $manifestHelper
$prepare = Join-Path $testRoot 'prepare-update-offline.ps1'
New-OfflinePreparationScript (Join-Path $PackagingDirectory 'prepare-update.ps1') $prepare

$previousVersion = '0.1.18'
$version = '0.1.23'
$repository = 'FahadArfin/Astra-Browser'
$releaseApi = "https://api.github.com/repos/$repository/releases/latest"
$releasePage = "https://github.com/$repository/releases/tag/v$version"
$downloadRoot = "https://github.com/$repository/releases/download/v$version"
$packageNames = @{
    Setup = "Astra-Browser-$version-win-x64-Setup.exe"
    Portable = "Astra-Browser-$version-win-x64-portable.zip"
}

$dist = [IO.Directory]::CreateDirectory((Join-Path $testRoot 'signed-fixtures')).FullName
$manifest = Join-Path $dist 'SHA256SUMS'
$signature = Join-Path $dist 'SHA256SUMS.p7s'
$files = @{}
$rows = foreach ($name in Get-ReleaseFileNames $version) {
    $bytes = [Text.Encoding]::ASCII.GetBytes("Inert fixture bytes for $name")
    $files[$name] = $bytes
    "$([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)))  $name"
}
[IO.File]::WriteAllLines($manifest, [string[]]$rows, [Text.Encoding]::ASCII)
$key = [Security.Cryptography.RSA]::Create(2048)
try {
    $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
        'CN=Astra Update Offline Fixture',
        $key,
        [Security.Cryptography.HashAlgorithmName]::SHA256,
        [Security.Cryptography.RSASignaturePadding]::Pkcs1
    )
    $now = [DateTimeOffset]::UtcNow
    $certificate = $request.CreateSelfSigned($now.AddMinutes(-1), $now.AddMinutes(10))
    try {
        $pin = Get-ReleaseCertificateFingerprint $certificate
        Write-ReleaseManifestSignature $manifest $signature $certificate
    }
    finally {
        $certificate.Dispose()
    }
}
finally {
    $key.Dispose()
}
$manifestBytes = [IO.File]::ReadAllBytes($manifest)
$signatureBytes = [IO.File]::ReadAllBytes($signature)
$portable = $files[$packageNames.Portable]
$setup = $files[$packageNames.Setup]
$modifiedManifest = [byte[]]$manifestBytes.Clone()
$modifiedManifest[0] = if ($modifiedManifest[0] -eq 48) { 49 } else { 48 }
$modifiedPackage = [byte[]]$portable.Clone()
$modifiedPackage[0] = $modifiedPackage[0] -bxor 1

Test-Preparation 'signed-setup' 'Setup' $pin $manifestBytes $setup $setup '' $true
Test-Preparation 'signed-portable' 'Portable' $pin.ToLowerInvariant() $manifestBytes $portable $portable '' $true
Test-Preparation 'wrong-publisher' 'Portable' ('0' * 64) $manifestBytes $portable $portable 'trusted publisher fingerprint' $false
Test-Preparation 'changed-manifest' 'Portable' $pin $modifiedManifest $portable $portable 'checksums do not match the publisher signature' $false
Test-Preparation 'conflicting-metadata' 'Portable' $pin $manifestBytes $modifiedPackage $modifiedPackage 'the signed manifest disagree' $false
Test-Preparation 'changed-package' 'Portable' $pin $manifestBytes $modifiedPackage $portable 'Size or SHA-256 mismatch' $true

Write-Host "Offline update preparation fixtures passed in $testRoot."
