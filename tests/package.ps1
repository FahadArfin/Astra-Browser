#Requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$DistDir,

    [Parameter(Mandatory)]
    [string]$OutputRoot
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Get-UninstallEntry([Microsoft.Win32.RegistryHive]$Hive, [Microsoft.Win32.RegistryView]$View) {
    $baseKey = [Microsoft.Win32.RegistryKey]::OpenBaseKey($Hive, $View)
    try {
        $key = $baseKey.OpenSubKey($uninstallKey)
        if ($null -ne $key) {
            try {
                return [ordered]@{
                    DisplayName = $key.GetValue('DisplayName')
                    DisplayVersion = $key.GetValue('DisplayVersion')
                    InstallLocation = $key.GetValue('InstallLocation')
                    UninstallString = $key.GetValue('UninstallString')
                    QuietUninstallString = $key.GetValue('QuietUninstallString')
                }
            }
            finally {
                $key.Dispose()
            }
        }
    }
    finally {
        $baseKey.Dispose()
    }
}

function Get-ShortcutTarget([string]$Path) {
    $shell = New-Object -ComObject WScript.Shell
    try {
        $link = $shell.CreateShortcut($Path)
        try {
            return $link.TargetPath
        }
        finally {
            [Runtime.InteropServices.Marshal]::FinalReleaseComObject($link) | Out-Null
        }
    }
    finally {
        [Runtime.InteropServices.Marshal]::FinalReleaseComObject($shell) | Out-Null
    }
}

function Invoke-Nsis([string]$Path, [string]$ArgumentLine) {
    $info = [Diagnostics.ProcessStartInfo]::new($Path, $ArgumentLine)
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $work
    $process = [Diagnostics.Process]::Start($info)
    try {
        if (-not $process.WaitForExit(60000)) {
            $process.Kill($true)
            throw "Timed out waiting for $Path."
        }
        return $process.ExitCode
    }
    finally {
        $process.Dispose()
    }
}

function Assert-FileHash([string]$Path, [string]$Expected) {
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Expected) {
        throw "SHA-256 mismatch for $Path."
    }
    return $actual
}

function Test-SandboxBundle([string]$Folder, [string]$Scratch, [string]$ExecutableHash, [string]$PreparerHash) {
    $preparer = Join-Path $Folder 'Prepare Astra Sandbox.ps1'
    $null = Assert-FileHash $preparer $PreparerHash
    $configPath = & $preparer -StagingParent $Scratch
    [xml]$document = Get-Content -LiteralPath $configPath -Raw
    $config = $document.Configuration
    $mapping = @($config.MappedFolders.MappedFolder)
    $payload = Join-Path (Split-Path -Parent $configPath) 'payload'
    if ($mapping.Count -ne 1 -or $mapping[0].HostFolder -cne $payload -or
        $mapping[0].SandboxFolder -cne 'C:\AstraPayload' -or $mapping[0].ReadOnly -cne 'true') {
        throw 'Windows Sandbox must map only its staged payload folder, read-only.'
    }
    $files = @(Get-ChildItem -LiteralPath $payload -Force)
    if ($files.Count -ne 1 -or $files[0].Name -cne 'astra.exe' -or $files[0].PSIsContainer) {
        throw 'The Windows Sandbox payload must contain only the reviewed executable.'
    }
    foreach ($setting in @('ClipboardRedirection', 'AudioInput', 'VideoInput', 'PrinterRedirection', 'vGPU')) {
        if ($config.$setting -cne 'Disable') {
            throw "Windows Sandbox must disable $setting."
        }
    }
    if ($config.ProtectedClient -cne 'Enable' -or $config.Networking -cne 'Enable') {
        throw 'Windows Sandbox must request Protected Client and network access.'
    }
    $command = $config.LogonCommand.Command
    if ($command -cnotmatch '^C:\\Windows\\System32\\WindowsPowerShell\\v1\.0\\powershell\.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand ([A-Za-z0-9+/=]+)$') {
        throw 'Windows Sandbox must run its guest preparation command.'
    }
    $guest = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Matches[1]))
    if (-not $guest.Contains("-ne '$($ExecutableHash.ToUpperInvariant())'")) {
        throw 'The guest must verify the reviewed executable hash.'
    }
    return (Assert-FileHash $files[0].FullName $ExecutableHash)
}

function Invoke-UiSmoke([string]$Exe, [string]$Label) {
    $smokeOut = Join-Path $evidence $Label
    [IO.Directory]::CreateDirectory($smokeOut) | Out-Null
    $log = Join-Path $smokeOut 'harness.log'
    $reportPath = Join-Path $smokeOut 'results.json'
    $report.smoke[$Label] = $reportPath
    & $python (Join-Path $PSScriptRoot 'smoke.py') --exe $Exe --out $smokeOut *> $log
    if ($LASTEXITCODE -ne 0) {
        throw "$Label UI smoke test failed. See $log."
    }
    $result = Get-Content -Raw -LiteralPath $reportPath | ConvertFrom-Json -AsHashtable
    if ($result.status -ne 'passed' -or $result.executable -ine $Exe) {
        throw "Unexpected $Label UI smoke test results in $reportPath."
    }
}

if (-not $IsWindows -or -not [Environment]::Is64BitOperatingSystem) {
    throw 'Astra package tests require 64-bit Windows.'
}

$dist = (Resolve-Path -LiteralPath $DistDir).Path
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputRoot)
$distPrefix = $dist.TrimEnd('\') + '\'
if (($output.TrimEnd('\') -ieq $dist.TrimEnd('\')) -or
    $output.StartsWith($distPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'OutputRoot must be outside DistDir.'
}

$runId = [Guid]::NewGuid().ToString('N')
$evidence = Join-Path $output "package-$runId"
$tempRoot = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath([IO.Path]::GetTempPath()))
$work = Join-Path $tempRoot "astra-package-$runId"
$install = Join-Path $work 'Astra Browser'
$portable = Join-Path $work 'Portable Astra Browser'
$installedExe = Join-Path $install 'astra.exe'
$uninstaller = Join-Path $install 'Uninstall Astra Browser.exe'
$uninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\AstraBrowser'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Astra Browser.lnk'
$commonShortcut = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'Astra Browser.lnk'
$defaultInstall = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs\Astra Browser'
$expectedInstalledData = 'preserve-this-test-file.txt'

[IO.Directory]::CreateDirectory($evidence) | Out-Null
$reportPath = Join-Path $evidence 'results.json'
$failures = [Collections.Generic.List[string]]::new()
$report = [ordered]@{
    status = 'failed'
    distribution = $dist
    evidence = $evidence
    scratch = $work
    inputs = [ordered]@{}
    documentation = [ordered]@{
        repository = [ordered]@{}
        installed = [ordered]@{}
        portable = [ordered]@{}
    }
    setup = [ordered]@{ path = $install; attempted = $false; registration = $null; shortcut = $null }
    portable = [ordered]@{ path = $portable; executable_sha256 = $null }
    uninstall = [ordered]@{ attempted = $false; verified = $false }
    smoke = [ordered]@{}
    failures = $failures
    scratch_removed = $false
}

$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$mutex = [Threading.Mutex]::new($false, "Global\AstraBrowserPackageSmoke-$sid")
$ownsMutex = $false
try {
    try {
        $ownsMutex = $mutex.WaitOne(0)
    }
    catch [Threading.AbandonedMutexException] {
        $ownsMutex = $true
    }
    if (-not $ownsMutex) {
        throw 'Another Astra package test is using this Windows account.'
    }
    if (Get-Process -Name 'astra' -ErrorAction SilentlyContinue) {
        throw 'An Astra Browser process is already running.'
    }
    $knownInstalls = @($defaultInstall, $shortcut, $commonShortcut)
    foreach ($folder in @('ProgramFiles', 'ProgramFilesX86')) {
        $programFiles = [Environment]::GetFolderPath($folder)
        if ($programFiles) {
            $knownInstalls += Join-Path $programFiles 'Astra Browser'
        }
    }
    foreach ($path in $knownInstalls) {
        if (Test-Path -LiteralPath $path) {
            throw "Existing Astra Browser installation or shortcut at $path."
        }
    }
    foreach ($hive in @('CurrentUser', 'LocalMachine')) {
        foreach ($view in @('Registry64', 'Registry32')) {
            if ($null -ne (Get-UninstallEntry $hive $view)) {
                throw "Existing Astra Browser uninstall registration in $hive ($view)."
            }
        }
    }

    $manifest = @{}
    foreach ($line in (Get-Content -LiteralPath (Join-Path $dist 'SHA256SUMS'))) {
        if ($line -notmatch '^(?<hash>[a-f0-9]{64})  (?<name>[a-z0-9][a-z0-9_.-]*)$' -or
            $manifest.ContainsKey($Matches.name)) {
            throw "Malformed or duplicate SHA256SUMS entry: $line"
        }
        $manifest[$Matches.name] = $Matches.hash
    }
    $setupNames = @($manifest.Keys | Where-Object { $_ -match '^Astra-Browser-\d+\.\d+\.\d+-win-x64-Setup\.exe$' })
    if ($manifest.Count -ne 4 -or -not $manifest.ContainsKey('THIRD_PARTY_NOTICES.txt') -or $setupNames.Count -ne 1 -or -not $manifest.ContainsKey('astra.exe')) {
        throw 'SHA256SUMS must identify astra.exe, one x64 setup, and its matching portable ZIP.'
    }
    $setupName = $setupNames[0]
    $zipName = $setupName -replace '-Setup\.exe$', '-portable.zip'
    if (-not $manifest.ContainsKey($zipName)) {
        throw "SHA256SUMS is missing $zipName."
    }
    $version = [regex]::Match($setupName, '\d+\.\d+\.\d+').Value
    $exeHash = $manifest['astra.exe']
    foreach ($name in $manifest.Keys) {
        $report.inputs[$name] = Assert-FileHash (Join-Path $dist $name) $manifest[$name]
    }
    $repository = Join-Path $PSScriptRoot '..'
    $preparerHash = (Get-FileHash -LiteralPath (Join-Path $repository 'packaging\Prepare Astra Sandbox.ps1') -Algorithm SHA256).Hash
    $documentNames = @('GPU_VIDEO.md', 'KNOWN_LIMITATIONS.md')
    foreach ($name in $documentNames) {
        $hash = Get-FileHash -LiteralPath (Join-Path $repository $name) -Algorithm SHA256
        $report.documentation.repository[$name] = $hash.Hash.ToLowerInvariant()
    }

    $python = (Get-Command python.exe -CommandType Application | Select-Object -First 1).Source
    if (Test-Path -LiteralPath $work) {
        throw "Scratch directory already exists at $work."
    }
    [IO.Directory]::CreateDirectory($work) | Out-Null
    $markerCreated = $false
    try {
        $report.setup.attempted = $true
        $report.setup.exit_code = Invoke-Nsis (Join-Path $dist $setupName) "/S /D=$install"
        if ($report.setup.exit_code -ne 0) {
            throw "Setup exited with code $($report.setup.exit_code)."
        }

        $retained = Join-Path $install $expectedInstalledData
        [IO.File]::WriteAllText($retained, $runId)
        $markerCreated = $true

        $report.setup.executable_sha256 = Assert-FileHash $installedExe $exeHash
        $report.setup.sandbox_payload_sha256 = Test-SandboxBundle $install $work $exeHash $preparerHash
        $report.setup.notices_sha256 = Assert-FileHash (Join-Path $install 'THIRD_PARTY_NOTICES.txt') $manifest['THIRD_PARTY_NOTICES.txt']
        foreach ($name in $documentNames) {
            $report.documentation.installed[$name] = Assert-FileHash (Join-Path $install $name) $report.documentation.repository[$name]
        }
        if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) {
            throw 'Setup did not create its uninstaller.'
        }
        $entry = Get-UninstallEntry CurrentUser Registry64
        $report.setup.registration = $entry
        if ($null -eq $entry -or $entry.DisplayName -ne 'Astra Browser' -or $entry.DisplayVersion -ne $version -or
            $entry.InstallLocation -ine $install -or $entry.UninstallString -ine ('"' + $uninstaller + '"') -or
            $entry.QuietUninstallString -ine ('"' + $uninstaller + '" /S')) {
            throw 'Setup did not write the expected per-user uninstall registration.'
        }
        if (-not (Test-Path -LiteralPath $shortcut -PathType Leaf)) {
            throw 'Setup did not create the expected Start menu shortcut.'
        }
        $report.setup.shortcut = Get-ShortcutTarget $shortcut
        if ($report.setup.shortcut -ine $installedExe) {
            throw 'The Start menu shortcut does not target the installed executable.'
        }

        Invoke-UiSmoke $installedExe 'installed'
    }
    catch {
        $failures.Add($_.Exception.Message)
    }
    finally {
        try {
            if (Test-Path -LiteralPath $uninstaller -PathType Leaf) {
                $entry = Get-UninstallEntry CurrentUser Registry64
                if (($null -ne $entry -and $entry.InstallLocation -ine $install) -or
                    ((Test-Path -LiteralPath $shortcut) -and (Get-ShortcutTarget $shortcut) -ine $installedExe)) {
                    throw 'Uninstall refused a registration or shortcut outside the test installation.'
                }
                $report.uninstall.attempted = $true
                # Run a scratch copy with NSIS's in-place switch so the actual
                # uninstall process can remove the installed copy and report its result.
                $stagedUninstaller = Join-Path $work 'uninstall-run.exe'
                [IO.File]::Copy($uninstaller, $stagedUninstaller)
                $report.uninstall.exit_code = Invoke-Nsis $stagedUninstaller "/S _?=$install"
                if ($report.uninstall.exit_code -ne 0) {
                    throw "Uninstaller exited with code $($report.uninstall.exit_code)."
                }
            }
            if ($null -ne (Get-UninstallEntry CurrentUser Registry64) -or
                $null -ne (Get-UninstallEntry CurrentUser Registry32) -or
                (Test-Path -LiteralPath $shortcut)) {
                throw 'Astra Browser uninstall registration or shortcut remains after setup/uninstall.'
            }
            if ($report.uninstall.attempted) {
                $remaining = @(if (Test-Path -LiteralPath $install) { Get-ChildItem -LiteralPath $install -Force })
                if ($markerCreated) {
                    if ($remaining.Count -ne 1 -or $remaining[0].Name -ne $expectedInstalledData -or
                        [IO.File]::ReadAllText((Join-Path $install $expectedInstalledData)) -ne $runId) {
                        throw 'Uninstall left unexpected files or removed the test file it should preserve.'
                    }
                }
                elseif ($remaining.Count -ne 0) {
                    throw 'Uninstall left unexpected files in the test installation.'
                }
                $report.uninstall.verified = $true
            }
        }
        catch {
            $failures.Add($_.Exception.Message)
        }
    }

    try {
        Expand-Archive -LiteralPath (Join-Path $dist $zipName) -DestinationPath $portable
        $portableExe = Join-Path $portable 'astra.exe'
        $report.portable.executable_sha256 = Assert-FileHash $portableExe $exeHash
        $report.portable.sandbox_payload_sha256 = Test-SandboxBundle $portable $work $exeHash $preparerHash
        $report.portable.notices_sha256 = Assert-FileHash (Join-Path $portable 'THIRD_PARTY_NOTICES.txt') $manifest['THIRD_PARTY_NOTICES.txt']
        foreach ($name in $documentNames) {
            $report.documentation.portable[$name] = Assert-FileHash (Join-Path $portable $name) $report.documentation.repository[$name]
        }
        if (-not (Test-Path -LiteralPath (Join-Path $portable 'Launch Astra Portable.cmd') -PathType Leaf)) {
            throw 'The portable archive is missing its launcher.'
        }
        Invoke-UiSmoke $portableExe 'portable'
    }
    catch {
        $failures.Add($_.Exception.Message)
    }
}
catch {
    $failures.Add($_.Exception.Message)
}
finally {
    try {
        if ($ownsMutex -and $report.setup.attempted -and (Test-Path -LiteralPath $work)) {
            if ($null -eq (Get-UninstallEntry CurrentUser Registry64) -and
                $null -eq (Get-UninstallEntry CurrentUser Registry32) -and -not (Test-Path -LiteralPath $shortcut)) {
                $resolvedWork = (Resolve-Path -LiteralPath $work).Path
                if ([IO.Path]::GetDirectoryName($resolvedWork) -ine $tempRoot -or
                    [IO.Path]::GetFileName($resolvedWork) -ne "astra-package-$runId" -or
                    ((Get-Item -LiteralPath $resolvedWork).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    throw "Scratch cleanup refused an unexpected path at $resolvedWork."
                }
                Remove-Item -LiteralPath $resolvedWork -Recurse -Force
                $report.scratch_removed = $true
            }
            else {
                $failures.Add("Scratch files retained at $work because an uninstall registration or shortcut remains.")
            }
        }
    }
    catch {
        $failures.Add($_.Exception.Message)
    }
    finally {
        if ($ownsMutex) { $mutex.ReleaseMutex() }
        $mutex.Dispose()
    }

    if ($failures.Count -eq 0 -and $report.uninstall.verified) {
        $report.status = 'passed'
    }
    $report | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $reportPath -Encoding utf8
    Write-Host "Package test evidence: $evidence"
}

if ($report.status -ne 'passed') {
    throw "Package test failed. See $reportPath. $($failures -join ' ')"
}
