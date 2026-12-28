[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Probe
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$workflow = "$env:GITHUB_REPOSITORY/.github/workflows/windows-desktop.yml@refs/heads/main"
if (-not $IsWindows -or -not [Environment]::Is64BitProcess -or
    $env:ASTRA_DESKTOP_SCOPE -cne 'low-probe' -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:RUNNER_OS -cne 'Windows' -or
    $env:RUNNER_ARCH -cne 'X64' -or $env:ImageOS -cne 'win22' -or
    $env:GITHUB_REPOSITORY -ine 'FahadArfin/Astra-Browser' -or
    $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or $env:GITHUB_REF -cne 'refs/heads/main' -or
    $env:GITHUB_WORKFLOW_REF -cne $workflow -or $env:GITHUB_RUN_ID -cnotmatch '^[0-9]{1,18}$' -or
    $env:GITHUB_SHA -cnotmatch '^[a-f0-9]{40}$' -or $env:GITHUB_WORKFLOW_SHA -cne $env:GITHUB_SHA -or
    (Test-Path Env:GH_TOKEN) -or (Test-Path Env:GITHUB_TOKEN)) {
    throw 'This fixture requires the opt-in Astra workflow on a disposable GitHub-hosted Server 2022 VM.'
}

if ($env:ASTRA_BUILD_SHA256 -cnotmatch '^[a-f0-9]{64}$' -or
    $env:ASTRA_LOWPROBE_SHA256 -cnotmatch '^[a-f0-9]{64}$') {
    throw 'The candidate and fixture digest gates must complete first.'
}

function Set-FixtureDirectoryAcl {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][Security.Principal.SecurityIdentifier]$RunnerIdentity,
        [Parameter(Mandatory)][Security.Principal.SecurityIdentifier]$TestIdentity,
        [Parameter(Mandatory)][Security.AccessControl.FileSystemRights]$TestAccess,
        [Parameter(Mandatory)][Security.AccessControl.InheritanceFlags]$TestInheritance,
        [switch]$GrantRestrictedTraversal
    )

    $security = [Security.AccessControl.DirectorySecurity]::new()
    $security.SetOwner($RunnerIdentity)
    $security.SetAccessRuleProtection($true, $false)
    $inheritance = [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    $noPropagation = [Security.AccessControl.PropagationFlags]::None
    $allow = [Security.AccessControl.AccessControlType]::Allow
    $system = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
    foreach ($identity in @($RunnerIdentity, $system)) {
        $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $identity, 'FullControl', $inheritance, $noPropagation, $allow))
    }
    $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $TestIdentity, $TestAccess, $TestInheritance, $noPropagation, $allow))
    if ($GrantRestrictedTraversal) {
        $restricted = [Security.Principal.SecurityIdentifier]::new('S-1-5-12')
        $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $restricted, 'ReadAndExecute', 'None', $noPropagation, $allow))
    }
    Set-Acl -LiteralPath $Path -AclObject $security
}

function Get-VerifiedInput {
    param([string]$Source, [string]$Destination, [string]$Expected)

    $sourceItem = Get-Item -LiteralPath $Source
    if ($sourceItem.PSIsContainer -or $sourceItem.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint) -or
        (Get-FileHash -Algorithm SHA256 -LiteralPath $sourceItem.FullName).Hash.ToLowerInvariant() -cne $Expected) {
        throw 'The input differs from its gated executable.'
    }

    Copy-Item -LiteralPath $sourceItem.FullName -Destination $Destination
    $streams = @(Get-Item -LiteralPath $Destination -Stream *)
    if ($streams.Count -ne 1 -or $streams[0].Stream -cne ':$DATA') {
        throw 'The staged input must have only its unnamed data stream.'
    }
    $lock = [IO.File]::Open($Destination, 'Open', 'Read', 'Read')
    try {
        $digest = (Get-FileHash -Algorithm SHA256 -InputStream $lock).Hash.ToLowerInvariant()
        if ($digest -cne $Expected) {
            throw 'The staged executable differs from its gated digest.'
        }
        return $lock
    } catch {
        $lock.Dispose()
        throw
    }
}

$runner = [Security.Principal.WindowsIdentity]::GetCurrent()
$password = [Security.SecureString]::new()
$account = $null
$candidateLock = $null
$probeLock = $null
$failed = $false
$standard = 'STANDARD medium integrity, default elevation type, Administrators SID absent.'
$restrictedTokenAccess = 'Verified label and query access to the assigned token as the restricted user.'
$restrictedProfileAccess = 'Verified restricted metadata and write access to the disposable profile path.'
$pass = 'PASS scripted Astra caption, restricted host and runtime process job, zero remaining job processes.'
$runtimeVersion = $null
$stage = 'runner provisioning identity'
try {
    $runnerPrincipal = [Security.Principal.WindowsPrincipal]::new($runner)
    if ($runner.User.IsWellKnown([Security.Principal.WellKnownSidType]::LocalSystemSid) -or
        -not $runnerPrincipal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'The hosted provisioner requires an administrator logon.'
    }

    $stage = 'runner desktop session'
    if ([Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
        throw 'The hosted runner requires a desktop session.'
    }

    $stage = 'runner system NTFS volume'
    if ($env:SystemRoot -ine 'C:\Windows' -or ([IO.DriveInfo]::new('C')).DriveFormat -cne 'NTFS') {
        throw 'The fixture requires the system Windows directory on the expected NTFS volume.'
    }

    $stage = 'runner scratch directory ancestry'
    # Astra inspects every ancestor. Keep the fresh, explicitly ACL-scoped
    # fixture directly below the verified drive, outside shared profile trees.
    $scratchBase = 'C:\'
    $current = Get-Item -LiteralPath $scratchBase -Force
    while ($null -ne $current) {
        # DirectoryInfo.Parent returns a CLR object without provider-added properties.
        if ($current -isnot [IO.DirectoryInfo] -or $current.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
            throw 'The fixture needs a normal directory tree on the system NTFS volume.'
        }
        $current = $current.Parent
    }

    $stage = 'runner Windows build metadata'
    $os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    if ($os.CurrentBuildNumber -cne '20348' -or $os.UBR -notmatch '^\d{1,8}$') {
        throw 'Expected Windows Server 2022 build metadata.'
    }

    $stage = 'load fixture launcher'
    Add-Type -Path (Join-Path $PSScriptRoot 'hosted_lowprobe_launch.cs')

    $stage = 'provision standard account'
    $name = 'AstraT' + [Guid]::NewGuid().ToString('N').Substring(0, 12)
    foreach ($character in 'Aa3!'.ToCharArray()) {
        $password.AppendChar($character)
    }
    $alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%_-'
    for ($index = 0; $index -lt 32; $index++) {
        $password.AppendChar($alphabet[[Security.Cryptography.RandomNumberGenerator]::GetInt32($alphabet.Length)])
    }
    $password.MakeReadOnly()
    $account = New-LocalUser -Name $name -Password $password -AccountExpires ((Get-Date).AddHours(1)) -Description 'Disposable Astra GitHub Actions fixture'
    $usersSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    $adminsSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
    if ($account.SID -notin @(Get-LocalGroupMember -SID $usersSid | ForEach-Object SID)) {
        Add-LocalGroupMember -SID $usersSid -Member $account
    }
    if ($account.SID -in @(Get-LocalGroupMember -SID $adminsSid | ForEach-Object SID)) {
        throw 'The fixture account unexpectedly belongs to Administrators.'
    }

    $stage = 'stage gated binaries on NTFS'
    $root = (New-Item -ItemType Directory -Path (Join-Path $scratchBase $name)).FullName
    Set-FixtureDirectoryAcl $root $runner.User $account.SID 'ReadAndExecute' 'None' -GrantRestrictedTraversal
    $inputDirectory = (New-Item -ItemType Directory -Path (Join-Path $root 'input')).FullName
    $scratch = (New-Item -ItemType Directory -Path (Join-Path $root 'scratch')).FullName
    $syntheticHome = (New-Item -ItemType Directory -Path (Join-Path $root 'home')).FullName
    $children = 'ContainerInherit, ObjectInherit'
    Set-FixtureDirectoryAcl $inputDirectory $runner.User $account.SID 'ReadAndExecute' $children
    Set-FixtureDirectoryAcl $scratch $runner.User $account.SID 'Modify' $children -GrantRestrictedTraversal
    Set-FixtureDirectoryAcl $syntheticHome $runner.User $account.SID 'Modify' $children
    foreach ($directory in @('Local', 'Roaming', 'Temp')) {
        New-Item -ItemType Directory -Path (Join-Path $syntheticHome $directory) | Out-Null
    }

    $candidatePath = Join-Path $inputDirectory 'astra.exe'
    $probePath = Join-Path $inputDirectory 'lowprobe.exe'
    $candidateSource = Join-Path $env:GITHUB_WORKSPACE 'candidate/astra.exe'
    $candidateLock = Get-VerifiedInput $candidateSource $candidatePath $env:ASTRA_BUILD_SHA256
    $probeLock = Get-VerifiedInput $Probe $probePath $env:ASTRA_LOWPROBE_SHA256

    Write-Host "Windows build $($os.CurrentBuildNumber).$($os.UBR)"
    Write-Host "Verified Astra SHA-256 $env:ASTRA_BUILD_SHA256"
    Write-Host "Verified probe SHA-256 $env:ASTRA_LOWPROBE_SHA256"
    $stage = 'run fixture under a fresh local logon'
    $capture = Join-Path $root 'fixture.log'
    $result = [AstraHostedLowProbe]::Run($account.Name, $account.SID.Value, $runner.User.Value,
        $password, $probePath, $candidatePath, $scratch, $syntheticHome, $capture)

    $stage = 'verify the broker result'
    if ((Get-Item -LiteralPath $capture).Length -gt 16384) {
        throw 'Unexpected fixture output size.'
    }
    $lines = @(Get-Content -LiteralPath $capture)
    if ($result -ne 0) {
        $diagnostics = @(
            $standard
            $restrictedTokenAccess
            $restrictedProfileAccess
            'Reapplied the reviewed DACL to the assigned Astra token.'
            'Suspended Astra host token, object labels and job verified.'
            'Observed the scripted Astra caption on the private desktop.'
            'DIAG startup dialog read attempted.'
        )
        $diagnosticPattern = '^DIAG (' + (@(
            'windows (created )?frame [01] dialog [01]'
            'loopback connections [0-9]{1,10} requests [0-9]{1,10} matching [0-9]{1,10} served [01]'
            'job active [0-9]{1,10} total [0-9]{1,10}'
            'profile root [01] default [01] marker [01] lock [01] database [01]'
            'webview profile root [01] runtime [01]'
            'restricted profile depth [0-9]{1,10} error [0-9]{1,10}'
            'thread desktop (fixture-name|other-name|error [0-9]{1,10})'
            'thread cpu (kernel-ms [0-9]{1,20} user-ms [0-9]{1,20}|error [0-9]{1,10})'
            'thread windows (frame [01] dialog [01]|error [0-9]{1,10})'
            'startup dialog title [a-z-]{1,32} message [a-z-]{1,32} status (none|[a-f0-9]{8})'
            'startup dialog identity (changed|unreadable) error [0-9]{1,10}'
            'startup dialog enumeration primary [0-2] desktop [01]'
        ) -join '|') + ')$'
        foreach ($line in $lines) {
            if ($line -cin $diagnostics -or $line -cmatch $diagnosticPattern) {
                Write-Host "Fixture $line"
            } elseif ($line.StartsWith('DIAG startup dialog ', [StringComparison]::Ordinal)) {
                Write-Host 'Fixture DIAG startup dialog record rejected by the diagnostic format.'
            }
        }
        $failure = $lines | Where-Object { $_ -cmatch '^[a-zA-Z][a-zA-Z0-9 ._-]{1,95} \([0-9]{1,10}\)$' } |
            Select-Object -Last 1
        if ($failure) {
            Write-Host "Fixture stage $failure"
        }
        Write-Host "Fixture exit code $result"
        throw 'The fixture did not complete.'
    }
    $versions = @($lines | Where-Object { $_ -cmatch '^Evergreen [0-9]{1,8}(\.[0-9]{1,8}){3}$' })
    if ($lines -cnotcontains $standard -or $lines -cnotcontains $restrictedTokenAccess -or
        $lines -cnotcontains $restrictedProfileAccess -or
        $lines -cnotcontains $pass -or $versions.Count -ne 1) {
        throw 'The fixture exit code lacks the expected token, profile, runtime and cleanup evidence.'
    }
    $runtimeVersion = $versions[0]
} catch {
    $failed = $true
    $failure = $_.Exception
    while ($null -ne $failure.InnerException) {
        $failure = $failure.InnerException
    }
    if ($failure -is [ComponentModel.Win32Exception]) {
        Write-Host "FAIL $stage ($($failure.Message), Win32 $($failure.NativeErrorCode))"
    } elseif ($failure -is [TimeoutException]) {
        Write-Host "FAIL $stage (time limit exceeded)"
    } else {
        Write-Host "FAIL $stage"
    }
} finally {
    if ($null -ne $candidateLock) { $candidateLock.Dispose() }
    if ($null -ne $probeLock) { $probeLock.Dispose() }
    $password.Dispose()
    $runner.Dispose()
    if ($null -ne $account) {
        try {
            Remove-LocalUser -SID $account.SID
        } catch {
            $failed = $true
            Write-Host 'FAIL temporary local account cleanup; hosted VM disposal required.'
        }
    }
}

if ($failed) { throw 'The disposable standard-user fixture did not verify.' }
Write-Host $standard
Write-Host $restrictedTokenAccess
Write-Host $restrictedProfileAccess
Write-Host $runtimeVersion
Write-Host $pass
