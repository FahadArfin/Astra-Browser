[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Out
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$workflowRef = "$env:GITHUB_REPOSITORY/.github/workflows/windows-desktop.yml@refs/heads/main"
if (-not $IsWindows -or $env:RUNNER_OS -cne 'Windows' -or $env:RUNNER_ARCH -cne 'X64' -or
    $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or $env:GITHUB_REF -cne 'refs/heads/main' -or
    $env:GITHUB_WORKFLOW_REF -cne $workflowRef -or $env:GITHUB_RUN_ID -notmatch '^[0-9]+$' -or
    (Test-Path Env:ASTRA_DIAGNOSTIC_DESKTOP)) {
    Write-Host 'FAIL  hosted Edge requires a GitHub-hosted Windows runner'
    exit 1
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
$rules = [System.Collections.Generic.List[string]]::new()
$addedPolicies = [System.Collections.Generic.List[string]]::new()
$policy = $null
$scratch = $null
$output = $null
$verification = $null
$stage = 'output directory validation'
$cleanupFailed = $false
$savedEnvironment = @{}

try {
    if (Test-Path -LiteralPath $Out) { throw 'Use a fresh result directory.' }
    $output = (New-Item -ItemType Directory -Path $Out).FullName

    $stage = 'verified build artifact'
    $candidate = Get-Item -LiteralPath $Exe
    $expectedCandidate = Join-Path $env:GITHUB_WORKSPACE 'candidate/astra.exe'
    if ($candidate.PSIsContainer -or $candidate.LinkType -or $candidate.FullName -ine $expectedCandidate) {
        throw 'Use the selected Astra build artifact.'
    }
    $candidateHash = (Get-FileHash -LiteralPath $candidate.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($candidateHash -cne $env:ASTRA_BUILD_SHA256) {
        throw 'The selected binary changed after download.'
    }

    $stage = 'runner process architecture'
    if (-not [Environment]::Is64BitProcess) { throw 'An x64 runner process is required.' }

    $stage = 'runner administrator token'
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'The runner requires an elevated token.'
    }

    $stage = 'runner local account source'
    if ((Get-LocalUser -SID $identity.User).PrincipalSource -ne 'Local') {
        throw 'The runner must use a local account.'
    }

    $stage = 'runner computer domain membership'
    if ((Get-CimInstance -ClassName Win32_ComputerSystem).PartOfDomain) {
        throw 'The runner must be outside a Windows domain.'
    }

    $stage = 'runner directory registration query'
    $joinStatus = (& "$env:SystemRoot/System32/dsregcmd.exe" /status 2>&1) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw 'Account registration state is unavailable.' }
    foreach ($field in 'AzureAdJoined', 'EnterpriseJoined', 'DomainJoined', 'WorkplaceJoined') {
        $stage = "runner directory registration ($field)"
        if ($joinStatus -notmatch "(?m)^\s*${field}\s*:\s*NO\s*$") {
            throw 'The runner must have no work or school registration.'
        }
    }

    $stage = 'runner saved Microsoft identity check'
    if (Test-Path -LiteralPath 'HKCU:\Software\Microsoft\IdentityCRL\StoredIdentities') {
        if (Get-ChildItem -LiteralPath 'HKCU:\Software\Microsoft\IdentityCRL\StoredIdentities' |
                Select-Object -First 1) {
            throw 'The runner account has a saved Microsoft identity.'
        }
    }
    $stage = 'runner active Edge process check'
    if (Get-Process -Name msedge -ErrorAction SilentlyContinue) {
        throw 'The runner must have no existing Edge session.'
    }
    # The image may contain first-run data for the default Edge profile. The fixture
    # passes a fresh user-data path and verifies it from Edge before installing anything.

    $stage = 'installed Edge discovery'
    $edge = @(${env:ProgramFiles(x86)}, $env:ProgramW6432, $env:ProgramFiles) |
        Where-Object { $_ } |
        ForEach-Object { Join-Path $_ 'Microsoft/Edge/Application/msedge.exe' } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        Select-Object -First 1
    if (-not $edge) { throw 'An installed copy of Microsoft Edge is required.' }
    $edge = (Resolve-Path -LiteralPath $edge).ProviderPath
    $edgePrograms = @(Get-ChildItem -LiteralPath (Split-Path -Parent $edge) -Recurse -File -Filter '*.exe')
    if ($edge -notin $edgePrograms.FullName) { throw 'Could not enumerate installed Edge executables.' }
    $stage = 'fixture scratch directory creation'
    $runnerTemp = (Resolve-Path -LiteralPath $env:RUNNER_TEMP).ProviderPath
    $nonce = [Guid]::NewGuid().ToString('N')
    $scratch = (New-Item -ItemType Directory -Path (Join-Path $runnerTemp "astra-hosted-edge-$nonce")).FullName

    $stage = 'Edge profile and sign-in policy checks'
    $policyValues = [ordered]@{
        BrowserSignin = 0
        ImplicitSignInEnabled = 0
        NonRemovableProfileEnabled = 0
        SyncDisabled = 1
        HideFirstRunExperience = 1
    }
    $policyPath = 'SOFTWARE\Policies\Microsoft\Edge'
    $conflictingValues = 'UserDataDir', 'DiskCacheDir', 'ProxySettings', 'ProxyMode',
        'ProxyServer', 'ProxyPacUrl', 'ProxyBypassList', 'ExtensionSettings', 'ExtensionInstallForcelist'
    foreach ($hive in 'LocalMachine', 'CurrentUser') {
        foreach ($view in 'Registry64', 'Registry32') {
            $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey($hive, $view)
            try {
                foreach ($branch in $policyPath, "$policyPath\Recommended") {
                    $existing = $base.OpenSubKey($branch)
                    if ($null -eq $existing) { continue }
                    try {
                        $names = $existing.GetValueNames()
                        if (($conflictingValues | Where-Object { $_ -in $names }) -or
                            ($existing.GetSubKeyNames() -contains 'ExtensionInstallForcelist')) {
                            throw 'Existing Edge policies could override the hosted fixture.'
                        }
                        foreach ($name in $policyValues.Keys) {
                            if ($name -in $names -and
                                ($existing.GetValueKind($name) -ne 'DWord' -or
                                 $existing.GetValue($name) -ne $policyValues[$name])) {
                                throw 'Existing Edge policies conflict with the hosted fixture.'
                            }
                        }
                    } finally { $existing.Dispose() }
                }
            } finally { $base.Dispose() }
        }
    }
    $policy = [Microsoft.Win32.Registry]::LocalMachine.CreateSubKey($policyPath)
    foreach ($name in $policyValues.Keys) {
        if ($name -notin $policy.GetValueNames()) {
            $policy.SetValue($name, $policyValues[$name], [Microsoft.Win32.RegistryValueKind]::DWord)
            $addedPolicies.Add($name)
        }
    }

    $stage = 'Windows Firewall profile enforcement for the hosted Edge fixture'
    $profiles = @(Get-NetFirewallProfile -PolicyStore ActiveStore)
    if ($profiles.Count -ne 3 -or ($profiles | Where-Object {
            $_.Enabled -ne 'True' -or $_.AllowLocalFirewallRules -eq 'False'
        })) {
        throw 'Windows Firewall must enforce local rules on every profile.'
    }
    # Only the IPv4 loopback address used by the fixture is outside these ranges.
    $remote = '0.0.0.0-127.0.0.0', '127.0.0.2-255.255.255.255', '::/0'
    foreach ($program in $edgePrograms) {
        $ruleName = "AstraHostedEdge-$nonce-$($rules.Count)"
        $stage = 'creating an outbound block for a hosted Edge executable'
        New-NetFirewallRule -Name $ruleName -DisplayName 'Astra hosted Edge fixture' `
            -PolicyStore PersistentStore -Direction Outbound -Action Block -Enabled True -Profile Any `
            -Program $program.FullName -RemoteAddress $remote | Out-Null
        $rules.Add($ruleName)
        $stage = 'reading back the effective outbound Edge block'
        $rule = Get-NetFirewallRule -Name $ruleName -PolicyStore ActiveStore
        $application = $rule | Get-NetFirewallApplicationFilter
        $address = $rule | Get-NetFirewallAddressFilter
        if ($rule.Enabled -ne 'True' -or $rule.Direction -ne 'Outbound' -or
            $rule.Action -ne 'Block' -or $rule.Profile -ne 'Any' -or
            $application.Program -ne $program.FullName -or
            (Compare-Object $remote @($address.RemoteAddress))) {
            throw 'An Edge outbound rule was not effective.'
        }
    }
    Write-Host 'PASS  hosted runner identity, Edge sign-in policies and remote network blocks verified'

    $stage = 'running the isolated stock Edge export and Astra import'
    $fixtureTemp = (New-Item -ItemType Directory -Path (Join-Path $scratch 'temp')).FullName
    foreach ($name in 'ASTRA_EDGE_HOSTED_EXECUTABLE', 'TEMP', 'TMP', 'DEBUG') {
        $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    }
    $env:ASTRA_EDGE_HOSTED_EXECUTABLE = $edge
    $env:TEMP = $fixtureTemp
    $env:TMP = $fixtureTemp
    $env:DEBUG = ''
    $raw = Join-Path $scratch 'fixture'
    & python -B (Join-Path $PSScriptRoot 'isolated_checks.py') --exe $candidate.FullName `
        --out $raw --seconds 75 roundtrip_edge *> (Join-Path $scratch 'runner.log')
    $exitCode = $LASTEXITCODE
    $logPath = Join-Path $raw 'roundtrip_edge.log'
    [string]$log = if (Test-Path -LiteralPath $logPath) { Get-Content -Raw -LiteralPath $logPath } else { '' }
    if ($exitCode -ne 0) {
        $stage = switch -Regex ($log) {
            'PASS  edge downloaded' { 'Astra import after Edge export'; break }
            'disposable Edge profile contained account state' { 'unsigned Edge profile verification'; break }
            'native (Edge new tab|new-tab address)' { 'stock Edge native new-tab fixture'; break }
            '(?m)^FAIL  .*?(folder dialog|Select Folder)' { 'stock Edge Load unpacked folder picker'; break }
            'dev-mode|dev-switch|disabled its developer mode' { 'Edge developer-mode UI'; break }
            'serviceworker|load-unpacked|Load unpacked' { 'loading the companion into Edge'; break }
            default { 'isolated Edge round trip, before verified export' }
        }
        throw 'The isolated fixture did not pass.'
    }

    $stage = 'checking candidate, export and persisted session evidence'
    $summary = Get-Content -Raw -LiteralPath (Join-Path $raw 'summary.json') | ConvertFrom-Json
    $case = $summary.cases.roundtrip_edge
    $results = Join-Path $raw 'roundtrip_edge'
    $result = Get-Content -Raw -LiteralPath (Join-Path $results 'roundtrip-result.json') | ConvertFrom-Json
    $exportHash = (Get-FileHash -LiteralPath (Join-Path $results 'companion-export.json') `
        -Algorithm SHA256).Hash.ToLowerInvariant()
    $requests = @($result.astra_requests_by_path.PSObject.Properties.Name)
    if ($case.exit -ne 0 -or $summary.sha256 -cne $candidateHash -or $result.sha256 -cne $candidateHash -or
        $result.export_sha256 -cne $exportHash -or $result.source_browser -cne 'edge' -or
        $result.installed_browser_version -notmatch '^([0-9]+\.[0-9]+\.[0-9]+\.[0-9]+)(?:\s|$)' -or
        'Microsoft Edge' -cnotin $result.source_user_agent_brands -or
        $result.companion_install_type -cne 'development' -or $result.offered_source_windows -ne 2 -or
        $result.selected_source_windows -ne 1 -or $result.tabs -ne 4 -or $result.session_verified -ne $true -or
        $result.native_edge_source_address -cnotin @('edge://newtab', 'edge://newtab/') -or
        $result.native_edge_tab_transferred -ne $true -or
        $result.source_remained_open_during_import -ne $true -or
        $result.source_request_during_preview -cne '/imported/96' -or
        $result.source_request_after_import -cne '/imported/97' -or
        $result.source_requests_by_path.'/imported/96' -ne 1 -or
        $result.source_requests_by_path.'/imported/97' -ne 1 -or
        $requests.Count -ne 1 -or $requests[0] -cne '/imported/0' -or
        $result.astra_requests_by_path.'/imported/0' -lt 1 -or
        $log -notmatch 'PASS  hosted Edge fixture profile had no signed-in account') {
        throw 'The isolated Edge evidence was incomplete.'
    }
    $verification = [ordered]@{
        status = 'passed'
        candidate_sha256 = $candidateHash
        export_sha256 = $exportHash
        elapsed_seconds = $case.elapsed_seconds
        source_browser = 'edge'
        installed_browser_version = ([regex]::Match($result.installed_browser_version, '^[0-9.]+')).Value
        companion_install_type = 'development'
        offered_source_windows = $result.offered_source_windows
        selected_source_windows = $result.selected_source_windows
        tabs = $result.tabs
        native_edge_tab_transferred = $true
        session_verified = $true
        source_remained_open_during_import = $true
        source_request_during_preview = $result.source_request_during_preview
        source_request_after_import = $result.source_request_after_import
        active_tab_only = $true
        signed_in = $false
    }
} catch {
    Write-Host "FAIL  hosted Edge verification stopped at $stage"
} finally {
    foreach ($name in $savedEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name], 'Process')
    }
    foreach ($ruleName in $rules) {
        try { Remove-NetFirewallRule -Name $ruleName -PolicyStore PersistentStore }
        catch { $cleanupFailed = $true }
    }
    if ($null -ne $policy) {
        foreach ($name in $addedPolicies) {
            try { $policy.DeleteValue($name) }
            catch { $cleanupFailed = $true }
        }
        $policy.Dispose()
    }
    if ($null -ne $scratch) {
        try {
            $folder = Get-Item -LiteralPath $scratch
            if ($folder.Parent.FullName -ne $runnerTemp -or $folder.Name -cne "astra-hosted-edge-$nonce" -or
                ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw 'Unexpected fixture scratch directory.'
            }
            Remove-Item -LiteralPath $folder.FullName -Recurse -Force
        } catch { $cleanupFailed = $true }
    }
}

if ($cleanupFailed) {
    Write-Host 'FAIL  hosted Edge fixture cleanup was incomplete'
    $stage = 'fixture cleanup'
    $verification = $null
}
if ($null -ne $output) {
    $report = if ($null -ne $verification) { $verification } else { @{ status = 'failed'; stage = $stage } }
    $report | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'hosted-edge-result.json') -Encoding utf8
}
if ($null -eq $verification) { exit 1 }
Write-Host 'PASS  installed Microsoft Edge exported a selected workspace and Astra restored it'
exit 0
