# PowerShell's PKCS#7 APIs keep signing keys in their existing certificate provider.
function Initialize-ReleaseCms {
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        Add-Type -AssemblyName System.Security
    }
    else {
        Add-Type -AssemblyName System.Security.Cryptography.Pkcs
    }
}

function Get-ReleaseFileNames([string]$Version) {
    'astra.exe'
    "Astra-Browser-$Version-win-x64-Setup.exe"
    "Astra-Browser-$Version-win-x64-portable.zip"
    'THIRD_PARTY_NOTICES.txt'
}

function Read-ReleaseMetadata([string]$Path, [int]$Limit) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        $size = $reader.BaseStream.Length
        if ($size -lt 1 -or $size -gt $Limit) {
            throw "Invalid release metadata size: $Path"
        }
        $bytes = $reader.ReadBytes([int]$size)
        if ($bytes.Length -ne $size -or $reader.BaseStream.ReadByte() -ne -1) {
            throw "Release metadata changed while reading: $Path"
        }
        return ,$bytes
    }
    finally {
        $reader.Dispose()
    }
}

function Get-ReleaseCertificateFingerprint(
    [Security.Cryptography.X509Certificates.X509Certificate2]$Certificate
) {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    try {
        return [BitConverter]::ToString($algorithm.ComputeHash($Certificate.RawData)).Replace('-', '')
    }
    finally {
        $algorithm.Dispose()
    }
}

function Write-ReleaseManifestSignature(
    [string]$ManifestPath,
    [string]$SignaturePath,
    [Security.Cryptography.X509Certificates.X509Certificate2]$Certificate
) {
    Initialize-ReleaseCms
    if (-not $Certificate.HasPrivateKey) {
        throw 'The publisher certificate needs access to its signing key.'
    }
    $manifest = Read-ReleaseMetadata $ManifestPath 2048
    $content = [Security.Cryptography.Pkcs.ContentInfo]::new($manifest)
    $cms = [Security.Cryptography.Pkcs.SignedCms]::new($content, $true)
    $signer = [Security.Cryptography.Pkcs.CmsSigner]::new(
        [Security.Cryptography.Pkcs.SubjectIdentifierType]::IssuerAndSerialNumber,
        $Certificate
    )
    $signer.IncludeOption = [Security.Cryptography.X509Certificates.X509IncludeOption]::EndCertOnly
    $signer.DigestAlgorithm = [Security.Cryptography.Oid]::new('2.16.840.1.101.3.4.2.1')
    $cms.ComputeSignature($signer, $true)
    [IO.File]::WriteAllBytes($SignaturePath, $cms.Encode())
}

function Confirm-ReleaseManifestSignature(
    [byte[]]$Manifest,
    [byte[]]$Signature,
    [string]$PublisherCertificateSha256
) {
    Initialize-ReleaseCms
    $envelope = [Security.Cryptography.Pkcs.SignedCms]::new()
    $envelope.Decode($Signature)
    if ($envelope.ContentInfo.ContentType.Value -ne '1.2.840.113549.1.7.1' -or
        $envelope.ContentInfo.Content.Length -ne 0 -or $envelope.SignerInfos.Count -ne 1) {
        throw 'Expected a detached signature with exactly one publisher.'
    }
    $content = [Security.Cryptography.Pkcs.ContentInfo]::new($Manifest)
    $cms = [Security.Cryptography.Pkcs.SignedCms]::new($content, $true)
    $cms.Decode($Signature)
    $signer = $cms.SignerInfos[0]
    if ($signer.DigestAlgorithm.Value -ne '2.16.840.1.101.3.4.2.1') {
        throw 'The release manifest signature must use SHA-256.'
    }
    if ($null -eq $signer.Certificate -or
        (Get-ReleaseCertificateFingerprint $signer.Certificate) -ine $PublisherCertificateSha256) {
        throw 'The release manifest signer does not match the trusted publisher fingerprint.'
    }
    # Trust comes from the independent certificate pin. No Windows chain lookup is needed.
    try {
        $signer.CheckSignature($true)
    }
    catch [Security.Cryptography.CryptographicException] {
        throw 'The checksums do not match the publisher signature.'
    }
}

function Get-SignedReleaseHashes(
    [string]$DistDir,
    [string]$Version,
    [string]$PublisherCertificateSha256
) {
    $manifest = Read-ReleaseMetadata (Join-Path $DistDir 'SHA256SUMS') 2048
    $signature = Read-ReleaseMetadata (Join-Path $DistDir 'SHA256SUMS.p7s') 65536
    Confirm-ReleaseManifestSignature $manifest $signature $PublisherCertificateSha256

    $expected = @(Get-ReleaseFileNames $Version)
    $hashes = [Collections.Generic.Dictionary[string, string]]::new([StringComparer]::Ordinal)
    $lines = [Text.Encoding]::ASCII.GetString($manifest) -split '\r?\n'
    for ($i = 0; $i -lt $lines.Length; $i++) {
        $line = $lines[$i]
        if ($line.Length -eq 0 -and $i -eq $lines.Length - 1) {
            break
        }
        if ($line -cnotmatch '^([0-9a-fA-F]{64})  ([A-Za-z0-9_.-]+)$') {
            throw 'Invalid file row in the signed release manifest.'
        }
        $name = $Matches[2]
        $hash = $Matches[1]
        if ($name -cnotin $expected -or $hashes.ContainsKey($name)) {
            throw "Unexpected or repeated release file in the signed manifest: $name"
        }
        $hashes.Add($name, $hash)
    }
    if ($hashes.Count -ne $expected.Count) {
        throw 'The signed release manifest does not include every required release file.'
    }
    return ,$hashes
}

function Confirm-SignedReleaseDistribution(
    [string]$DistDir,
    [string]$Version,
    [string]$PublisherCertificateSha256,
    [string]$FileName
) {
    $hashes = Get-SignedReleaseHashes $DistDir $Version $PublisherCertificateSha256
    $expected = @(Get-ReleaseFileNames $Version)
    if ($FileName -and $FileName -cnotin $expected) {
        throw 'Use an exact release file name from the signed manifest.'
    }
    $files = if ($FileName) { @($FileName) } else { $expected }
    foreach ($name in $files) {
        $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $DistDir $name)).Hash
        if ($actual -ine $hashes[$name]) {
            throw "Signed SHA-256 verification failed for $name."
        }
    }
}
