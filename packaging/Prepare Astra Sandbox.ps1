[CmdletBinding()]
param(
    [string]$AstraExe = (Join-Path $PSScriptRoot 'astra.exe'),
    [string]$StagingParent = [Environment]::GetFolderPath('LocalApplicationData'),
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# A sandbox gets a fresh copy of this one file, without its directory or NTFS streams.
$source = Get-Item -LiteralPath $AstraExe
if ($source -isnot [IO.FileInfo] -or $source.Name -ine 'astra.exe' -or
    ($source.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'Choose the regular astra.exe file from a verified release or local build.'
}

$parent = Get-Item -LiteralPath $StagingParent
if ($parent -isnot [IO.DirectoryInfo] -or $parent.FullName.Contains('%') -or
    $parent.Root.FullName -notmatch '^[A-Za-z]:\\$' -or
    [IO.DriveInfo]::new($parent.Root.FullName).DriveType -ne [IO.DriveType]::Fixed) {
    throw 'Choose an existing staging directory on a fixed local drive.'
}
for ($part = $parent; $null -ne $part; $part = $part.Parent) {
    if ($part.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Choose a staging directory outside redirected folders.'
    }
}

$bundle = Join-Path $parent.FullName ('AstraSandbox-' + [Guid]::NewGuid().ToString('N'))
$payload = Join-Path $bundle 'payload'
$binary = Join-Path $payload 'astra.exe'
$config = Join-Path $bundle 'Astra Isolated.wsb'
$bundleCreated = $false

try {
    # New-Item without -Force fails if the unique bundle path already exists.
    $null = New-Item -ItemType Directory -Path $bundle
    $bundleCreated = $true
    [IO.Directory]::CreateDirectory($payload) | Out-Null
    $inputFile = [IO.File]::OpenRead($source.FullName)
    try {
        $outputFile = [IO.File]::Open($binary, 'CreateNew', 'Write', 'None')
        try {
            $inputFile.CopyTo($outputFile)
        }
        finally {
            $outputFile.Dispose()
        }
    }
    finally {
        $inputFile.Dispose()
    }
    $sha256 = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash

    # All commands run inside the Windows guest. Local paths and verification
    # are independent of the host's active tab, profile and environment.
    $guestScript = @'
$ErrorActionPreference = 'Stop'
try {
    $folder = Join-Path $env:LOCALAPPDATA ('AstraIsolated-' + [Guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($folder) | Out-Null
    $exe = Join-Path $folder 'astra.exe'
    [IO.File]::Copy('C:\AstraPayload\astra.exe', $exe)
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne '@SHA256@') {
        throw 'The staged Astra binary changed. Close Windows Sandbox and prepare a fresh bundle.'
    }
    $profile = Join-Path $folder 'profile'
    Start-Process -FilePath $exe -WorkingDirectory $folder -ArgumentList ('--data-dir "{0}" --private --no-first-run --no-restore' -f $profile)
}
catch {
    $failure = $_
    try {
        Add-Type -AssemblyName System.Windows.Forms
        $message = "Astra could not start in Windows Sandbox.`r`n`r`n$($failure.Exception.Message)"
        [void][System.Windows.Forms.MessageBox]::Show($message, 'Astra Browser', 'OK', 'Error')
    }
    finally {
        throw $failure
    }
}
'@
    $guestScript = $guestScript.Replace('@SHA256@', $sha256)
    # EncodedCommand preserves the literal guest paths and avoids nested
    # quoting through Windows Sandbox's single Command element.
    $guestCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($guestScript))
    $hostFolder = [Security.SecurityElement]::Escape($payload)
    $networking = if ($Offline) { 'Disable' } else { 'Enable' }
    $document = @"
<Configuration>
  <vGPU>Disable</vGPU>
  <Networking>$networking</Networking>
  <AudioInput>Disable</AudioInput>
  <VideoInput>Disable</VideoInput>
  <ProtectedClient>Enable</ProtectedClient>
  <PrinterRedirection>Disable</PrinterRedirection>
  <ClipboardRedirection>Disable</ClipboardRedirection>
  <MappedFolders>
    <MappedFolder>
      <HostFolder>$hostFolder</HostFolder>
      <SandboxFolder>C:\AstraPayload</SandboxFolder>
      <ReadOnly>true</ReadOnly>
    </MappedFolder>
  </MappedFolders>
  <LogonCommand>
    <Command>C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand $guestCommand</Command>
  </LogonCommand>
</Configuration>
"@
    [IO.File]::WriteAllText($config, $document, [Text.UTF8Encoding]::new($false))
}
catch {
    $failure = $_
    if ($bundleCreated) {
        foreach ($file in @($config, $binary)) {
            try {
                [IO.File]::Delete($file)
            }
            catch {
                Write-Warning "Could not remove $file after staging failed. $_" -WarningAction Continue
            }
        }
        # Non-recursive deletion leaves unexpected contents alone.
        foreach ($directory in @($payload, $bundle)) {
            try {
                if ([IO.Directory]::Exists($directory)) {
                    [IO.Directory]::Delete($directory)
                }
            }
            catch {
                Write-Warning "Could not remove $directory after staging failed. $_" -WarningAction Continue
            }
        }
    }
    throw $failure
}

Write-Output $config
