param(
    [Parameter(Mandatory)]
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$packaging = Join-Path $PSScriptRoot '..\packaging'
$verify = Join-Path $packaging 'verify-release.ps1'
. (Join-Path $packaging 'release-manifest.ps1')

function Expect-Rejection([scriptblock]$Action, [string]$ExpectedMessage) {
    try {
        & $Action
    }
    catch {
        if ($_.Exception.Message -notlike "*$ExpectedMessage*") {
            throw
        }
        return
    }
    throw "Verification accepted a fixture that should fail: $ExpectedMessage"
}

$root = (Resolve-Path -LiteralPath $OutputRoot).ProviderPath
$dist = Join-Path $root ("signed-release-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $dist | Out-Null
$version = '0.1.23'
$manifest = Join-Path $dist 'SHA256SUMS'
$signature = Join-Path $dist 'SHA256SUMS.p7s'
$rows = foreach ($name in Get-ReleaseFileNames $version) {
    $path = Join-Path $dist $name
    [IO.File]::WriteAllText($path, "Fixture payload for $name")
    "$((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash)  $name"
}
[IO.File]::WriteAllLines($manifest, [string[]]$rows, [Text.Encoding]::ASCII)

$key = [Security.Cryptography.RSA]::Create(2048)
try {
    $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
        'CN=Astra Offline Fixture',
        $key,
        [Security.Cryptography.HashAlgorithmName]::SHA256,
        [Security.Cryptography.RSASignaturePadding]::Pkcs1
    )
    $now = [DateTimeOffset]::UtcNow
    $certificate = $request.CreateSelfSigned($now.AddMinutes(-1), $now.AddMinutes(10))
    try {
        $pin = Get-ReleaseCertificateFingerprint $certificate
        Write-ReleaseManifestSignature $manifest $signature $certificate
        & $verify -DistDir $dist -Version $version -PublisherCertificateSha256 $pin

        $single = Join-Path $dist 'single-package'
        New-Item -ItemType Directory -Path $single | Out-Null
        $portable = "Astra-Browser-$version-win-x64-portable.zip"
        Copy-Item -LiteralPath @($manifest, $signature, (Join-Path $dist $portable)) -Destination $single
        & $verify -DistDir $single -Version $version -PublisherCertificateSha256 $pin -FileName $portable
        Expect-Rejection {
            & $verify $single $version $pin -FileName "..\$portable"
        } 'exact release file name'
        Expect-Rejection {
            & $verify $single $version ('0' * 64) -FileName $portable
        } 'trusted publisher fingerprint'
        [IO.File]::AppendAllText((Join-Path $single $portable), 'Changed')
        Expect-Rejection {
            & $verify $single $version $pin -FileName $portable
        } 'Signed SHA-256 verification failed'

        Expect-Rejection { & $verify $dist $version ('0' * 64) } 'trusted publisher fingerprint'
        Expect-Rejection { & $verify $dist '0.1.17' $pin } 'Unexpected or repeated release file'

        $original = [IO.File]::ReadAllBytes($manifest)
        $modified = [byte[]]$original.Clone()
        $modified[0] = if ($modified[0] -eq 48) { 49 } else { 48 }
        [IO.File]::WriteAllBytes($manifest, $modified)
        Expect-Rejection { & $verify $dist $version $pin } 'checksums do not match the publisher signature'
        [IO.File]::WriteAllBytes($manifest, $original)

        $attached = [Security.Cryptography.Pkcs.SignedCms]::new(
            [Security.Cryptography.Pkcs.ContentInfo]::new($original), $false
        )
        $signer = [Security.Cryptography.Pkcs.CmsSigner]::new($certificate)
        $signer.IncludeOption = [Security.Cryptography.X509Certificates.X509IncludeOption]::EndCertOnly
        $signer.DigestAlgorithm = [Security.Cryptography.Oid]::new('2.16.840.1.101.3.4.2.1')
        $attached.ComputeSignature($signer, $true)
        [IO.File]::WriteAllBytes($signature, $attached.Encode())
        Expect-Rejection { & $verify $dist $version $pin } 'Expected a detached signature'
        Write-ReleaseManifestSignature $manifest $signature $certificate

        $app = Join-Path $dist 'astra.exe'
        [IO.File]::AppendAllText($app, 'Changed')
        Expect-Rejection { & $verify $dist $version $pin } 'Signed SHA-256 verification failed for astra.exe'
        [IO.File]::WriteAllText($app, 'Fixture payload for astra.exe')

        [IO.File]::AppendAllText($manifest, $rows[0] + "`n")
        Write-ReleaseManifestSignature $manifest $signature $certificate
        Expect-Rejection { & $verify $dist $version $pin } 'Unexpected or repeated release file'

        [IO.File]::WriteAllLines($manifest, [string[]]$rows[0..2], [Text.Encoding]::ASCII)
        Write-ReleaseManifestSignature $manifest $signature $certificate
        Expect-Rejection { & $verify $dist $version $pin } 'does not include every required release file'

        [IO.File]::WriteAllBytes($manifest, $original)
        Write-ReleaseManifestSignature $manifest $signature $certificate
        & $verify -DistDir $dist -Version $version -PublisherCertificateSha256 $pin.ToLowerInvariant()
    }
    finally {
        $certificate.Dispose()
    }
}
finally {
    $key.Dispose()
}
