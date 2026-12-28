[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Out,
    [switch]$VerifyNativeNewTab,
    [switch]$UseHostedInputDesktop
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

if ([bool]$UseHostedInputDesktop -ne ($env:ASTRA_DESKTOP_SCOPE -ceq 'edge-input') -or
    ($UseHostedInputDesktop -and $VerifyNativeNewTab)) {
    Write-Host 'FAIL  hosted input requires the dedicated Edge input workflow job'
    exit 1
}
$desktop = if ($UseHostedInputDesktop) { 'hosted-input-desktop' } else { 'isolated-non-input-desktop' }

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
$firewallError = $null
$nativeStatus = if ($VerifyNativeNewTab) { 'not_run' } else { 'not_requested' }
$defaultNativeStatus = $null
$astraLoadDiagnostic = $null
$sourceGroupPinVerified = $false
$destinationGroupPinVerified = $false

function ConvertTo-CanonicalFirewallSubnet([string]$Value) {
    $address, $mask = $Value -split '/', 2
    $ip = [System.Net.IPAddress]::Parse($address)
    if ($null -eq $mask) {
        # The provider may return a one-address subnet as a bare address.
        $prefix = $ip.GetAddressBytes().Length * 8
    } elseif ($mask.Contains('.')) {
        # ActiveStore can return an IPv4 netmask in dotted form.
        $bits = ($mask.Split('.') | ForEach-Object {
            [Convert]::ToString([byte]$_, 2).PadLeft(8, '0')
        }) -join ''
        if ($bits -cnotmatch '^1{1,32}0*$' -or $bits.Length -ne 32) {
            throw 'The Edge outbound rule returned an invalid netmask.'
        }
        $prefix = $bits.TrimEnd('0').Length
    } else {
        $prefix = [int]$mask
    }
    "$ip/$prefix"
}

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
    # Cover every IPv4 address except 127.0.0.1, and every IPv6 address.
    # Use nonzero prefix lengths and avoid the unspecified and broadcast range endpoints.
    $remote = @(
        '128.0.0.0/1', '0.0.0.0/2', '64.0.0.0/3', '96.0.0.0/4',
        '112.0.0.0/5', '120.0.0.0/6', '124.0.0.0/7', '126.0.0.0/8',
        '127.128.0.0/9', '127.64.0.0/10', '127.32.0.0/11', '127.16.0.0/12',
        '127.8.0.0/13', '127.4.0.0/14', '127.2.0.0/15', '127.1.0.0/16',
        '127.0.128.0/17', '127.0.64.0/18', '127.0.32.0/19', '127.0.16.0/20',
        '127.0.8.0/21', '127.0.4.0/22', '127.0.2.0/23', '127.0.1.0/24',
        '127.0.0.128/25', '127.0.0.64/26', '127.0.0.32/27', '127.0.0.16/28',
        '127.0.0.8/29', '127.0.0.4/30', '127.0.0.2/31', '127.0.0.0/32',
        '::/1', '8000::/1'
    )
    foreach ($program in $edgePrograms) {
        $ruleName = "AstraHostedEdge-$nonce-$($rules.Count)"
        $stage = 'creating an outbound block for a hosted Edge executable'
        New-NetFirewallRule -Name $ruleName -DisplayName 'Astra hosted Edge fixture' `
            -PolicyStore PersistentStore -Direction Outbound -Action Block -Enabled True -Profile Any `
            -Program $program.FullName -RemoteAddress $remote | Out-Null
        $rules.Add($ruleName)
        $stage = 'reading back the effective outbound Edge block'
        $effective = @(Get-NetFirewallRule -Name $ruleName -PolicyStore ActiveStore)
        if ($effective.Count -ne 1) { throw 'An Edge outbound rule was not unique.' }
        $rule = $effective[0]
        $application = $rule | Get-NetFirewallApplicationFilter
        $address = $rule | Get-NetFirewallAddressFilter
        $effectiveRemote = @($address.RemoteAddress | ForEach-Object { ConvertTo-CanonicalFirewallSubnet $_ })
        if ($rule.Enabled -ne 'True' -or $rule.Direction -ne 'Outbound' -or
            $rule.Action -ne 'Block' -or $rule.Profile -ne 'Any' -or
            [Environment]::ExpandEnvironmentVariables($application.Program) -ne $program.FullName -or
            $effectiveRemote.Count -ne $remote.Count -or (Compare-Object $remote $effectiveRemote)) {
            throw 'An Edge outbound rule was not effective.'
        }
    }
    Write-Host 'PASS  hosted runner identity, Edge sign-in policies and remote network blocks verified'

    $stage = 'running the isolated stock Edge export and Astra import'
    $fixtureTemp = (New-Item -ItemType Directory -Path (Join-Path $scratch 'temp')).FullName
    foreach ($name in 'ASTRA_EDGE_HOSTED_EXECUTABLE', 'ASTRA_EDGE_NATIVE_NEW_TAB', 'TEMP', 'TMP', 'DEBUG') {
        $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    }
    $env:ASTRA_EDGE_HOSTED_EXECUTABLE = $edge
    $env:ASTRA_EDGE_NATIVE_NEW_TAB = if ($VerifyNativeNewTab) { '1' } else { '0' }
    $env:TEMP = $fixtureTemp
    $env:TMP = $fixtureTemp
    $env:DEBUG = ''
    $raw = Join-Path $scratch 'fixture'
    $desktopArgs = @()
    if ($UseHostedInputDesktop) { $desktopArgs += '--hosted-edge-input' }
    & python -B (Join-Path $PSScriptRoot 'isolated_checks.py') --exe $candidate.FullName `
        --out $raw --seconds 75 @desktopArgs roundtrip_edge *> (Join-Path $scratch 'runner.log')
    $exitCode = $LASTEXITCODE
    $logPath = Join-Path $raw 'roundtrip_edge.log'
    [string]$log = if (Test-Path -LiteralPath $logPath) { Get-Content -Raw -LiteralPath $logPath } else { '' }
    $sourceGroupPinVerified = $log -cmatch '(?m)^ASTRA_EDGE_CHECKPOINT source_group_pin_verified\r?$'
    $destinationGroupPinVerified = $log -cmatch '(?m)^ASTRA_EDGE_CHECKPOINT destination_group_pin_verified\r?$'
    if ($exitCode -ne 0) {
        # Publish only known fixture phases and native probe outcomes.
        if ($VerifyNativeNewTab) {
            $nativeCodes = @(
                'observed', 'closed', 'different_layout', 'not_committed',
                'different_internal_address', 'different_address', 'different_https_origin',
                'msn_new_tab_origin', 'navigation_error', 'query_tabs_failed',
                'no_active_fixture_tab', 'create_tab_failed', 'invalid_probe_tab_id',
                'read_probe_failed', 'navigate_internal_failed', 'read_internal_failed',
                'restore_selection_failed', 'read_retained_tab_failed',
                'evaluation_timeout', 'target_closed', 'evaluation_failed'
            )
            $nativeMarkers = [regex]::Matches($log, '(?m)^ASTRA_EDGE_NATIVE_STATUS ([a-z_]+)\r?$')
            if ($nativeMarkers.Count -gt 0) {
                $key = $nativeMarkers[$nativeMarkers.Count - 1].Groups[1].Value
                if ($key -cin $nativeCodes) { $nativeStatus = $key }
            }
            $defaultMarkers = [regex]::Matches($log, '(?m)^ASTRA_EDGE_DEFAULT_NATIVE_STATUS ([a-z_]+)\r?$')
            if ($defaultMarkers.Count -gt 0) {
                $key = $defaultMarkers[$defaultMarkers.Count - 1].Groups[1].Value
                if ($key -cin $nativeCodes) { $defaultNativeStatus = $key }
            }
        }
        $astraMarkers = [regex]::Matches($log, '(?m)^ASTRA_EDGE_ASTRA_STATUS ([a-z_]+) ([a-z_]+)\r?$')
        if ($astraMarkers.Count -gt 0) {
            $last = $astraMarkers[$astraMarkers.Count - 1]
            $uiStatus = $last.Groups[1].Value
            $requestStatus = $last.Groups[2].Value
            if ($uiStatus -cin @(
                    'environment_startup_failed', 'controller_setup_failed', 'navigation_call_failed',
                    'other_native_error', 'astra_exited', 'active_frame_not_found',
                    'active_frame_disappeared', 'active_frame_minimized', 'active_frame_hidden',
                    'active_address_changed', 'view_unavailable', 'webview_data_directory_missing',
                    'no_terminal_ui_state', 'ui_probe_failed'
                ) -and $requestStatus -cin @(
                    'unexpected_fixture_request', 'active_fixture_request', 'no_fixture_request'
                )) {
                $astraLoadDiagnostic = [ordered]@{
                    ui = $uiStatus
                    request = $requestStatus
                }
            }
        }
        # The raw browser log remains in scratch.
        $fixtureStages = @{
            fixture_workspace = 'preparing the disposable workspace'
            launch_preflight = 'verifying the installed Edge launch'
            installed_browser_launch = 'launching the installed browser'
            disposable_profile = 'verifying the disposable Edge profile path'
            extension_install = 'loading the companion through Edge extensions'
            extension_worker = 'verifying the loaded companion service worker'
            primary_window = 'preparing the primary fixture window'
            native_tab = 'probing the stock Edge New Tab page'
            native_tab_fixture_identity = 'checking the fixture tabs after the stock New Tab probe'
            configure_workspace = 'pinning, grouping and muting the source tabs'
            secondary_window = 'preparing the excluded fixture window'
            source_tab_identity = 'verifying the selected source tabs'
            export_window = 'opening the companion export window'
            export_selection = 'selecting export windows and preferences'
            export_download = 'downloading the companion export'
            workspace_after_export = 'verifying the source workspace after export'
            export_contents = 'verifying the downloaded export contents'
            astra_startup = 'starting Astra for the import'
            astra_preview = 'previewing the Edge export in Astra'
            astra_restore = 'confirming the Edge import in Astra'
            astra_report = 'verifying the Astra transfer report'
            astra_session = 'verifying the committed Astra session'
            astra_active_frame = 'waiting for the imported Astra window and address'
            astra_active_tab = 'waiting for Astra to load the imported active tab'
            astra_runtime_error = 'checking an Astra runtime error after committing the import'
            source_after_import = 'verifying Edge can request a fixture page after the import'
            workspace_after_import = 'verifying the source workspace after import'
            source_shutdown = 'closing the source and releasing its profile'
            unsigned_profile = 'verifying the unsigned Edge profile'
            export_integrity = 'verifying the exported file after import'
        }
        $markers = [regex]::Matches($log, '(?m)^ASTRA_EDGE_STAGE ([a-z_]+)\r?$')
        $stage = 'starting the isolated Edge round trip'
        if ($markers.Count -gt 0) {
            $key = $markers[$markers.Count - 1].Groups[1].Value
            if ($fixtureStages.ContainsKey($key)) { $stage = $fixtureStages[$key] }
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
    $nativeTabTransferred = $result.native_edge_tab_transferred
    $expectedTabs = if ($VerifyNativeNewTab) { 4 } else { 3 }
    $nativeTabEvidence = if ($VerifyNativeNewTab) {
        $nativeTabTransferred -eq $true -and $result.native_edge_tab_status -ceq 'observed' -and
            $result.native_edge_source_address -cin @('edge://newtab', 'edge://newtab/') -and
            (($result.native_edge_open_method -ceq 'default_new_tab' -and
              $result.native_edge_default_tab_status -ceq 'observed') -or
             ($result.native_edge_open_method -ceq 'internal_address' -and
              $result.native_edge_default_tab_status -cin @('different_internal_address',
                  'different_address', 'different_https_origin', 'msn_new_tab_origin',
                  'navigation_error', 'not_committed')))
    } else {
        $nativeTabTransferred -eq $false -and $null -eq $result.native_edge_source_address -and
            $null -eq $result.native_edge_open_method -and $null -eq $result.native_edge_default_tab_status -and
            $result.native_edge_tab_status -ceq 'not_requested'
    }
    if ($case.exit -ne 0 -or $summary.sha256 -cne $candidateHash -or $result.sha256 -cne $candidateHash -or
        $result.export_sha256 -cne $exportHash -or $result.source_browser -cne 'edge' -or
        $result.desktop -cne $desktop -or
        $result.installed_browser_version -notmatch '^([0-9]+\.[0-9]+\.[0-9]+\.[0-9]+)(?:\s|$)' -or
        'Microsoft Edge' -cnotin $result.source_user_agent_brands -or
        $result.companion_install_type -cne 'development' -or $result.offered_source_windows -ne 2 -or
        $result.selected_source_windows -ne 1 -or $result.tabs -ne $expectedTabs -or
        -not $sourceGroupPinVerified -or -not $destinationGroupPinVerified -or
        $nativeTabTransferred -isnot [bool] -or -not $nativeTabEvidence -or $result.session_verified -ne $true -or
        $result.source_workspace_unchanged_after_export -ne $true -or
        $result.source_workspace_unchanged_after_import -ne $true -or
        $result.source_export_bytes_unchanged_after_import -ne $true -or
        $result.imported_search_engine -cne 'DuckDuckGo' -or
        @($result.imported_preference_categories).Count -ne 2 -or
        (Compare-Object @('search engine', 'home page') @($result.imported_preference_categories)) -or
        $result.source_remained_open_during_import -ne $true -or
        $result.source_request_during_preview -cne '/imported/96' -or
        $result.source_request_after_import -cne '/imported/97' -or
        $result.source_requests_by_path.'/imported/96' -ne 1 -or
        $result.source_requests_by_path.'/imported/97' -ne 1 -or
        $requests.Count -ne 1 -or $requests[0] -cne '/imported/0' -or
        $result.astra_requests_by_path.'/imported/0' -lt 1 -or
        $result.astra_active_document_verified -isnot [bool] -or $result.astra_active_document_verified -ne $true -or
        $log -notmatch 'PASS  hosted Edge fixture profile had no signed-in account') {
        throw 'The isolated Edge evidence was incomplete.'
    }
    $verification = [ordered]@{
        status = 'passed'
        candidate_sha256 = $candidateHash
        export_sha256 = $exportHash
        elapsed_seconds = $case.elapsed_seconds
        source_browser = 'edge'
        desktop = $desktop
        installed_browser_version = ([regex]::Match($result.installed_browser_version, '^[0-9.]+')).Value
        companion_install_type = 'development'
        offered_source_windows = $result.offered_source_windows
        selected_source_windows = $result.selected_source_windows
        tabs = $result.tabs
        native_edge_tab_transferred = $nativeTabTransferred
        native_edge_tab_status = $result.native_edge_tab_status
        native_edge_default_tab_status = $result.native_edge_default_tab_status
        native_edge_open_method = $result.native_edge_open_method
        session_verified = $true
        source_group_pin_verified = $sourceGroupPinVerified
        destination_group_pin_verified = $destinationGroupPinVerified
        source_workspace_unchanged = $true
        source_export_bytes_unchanged_after_import = $true
        imported_preference_categories = $result.imported_preference_categories
        source_remained_open_during_import = $true
        source_request_during_preview = $result.source_request_during_preview
        source_request_after_import = $result.source_request_after_import
        active_tab_only = $true
        astra_active_document_verified = $true
        signed_in = $false
    }
} catch {
    if ($stage -like '*outbound*') {
        $errorId = [regex]::Match($_.FullyQualifiedErrorId, '^HRESULT (0x[0-9a-fA-F]{8})(?:,|$)')
        $firewallError = [ordered]@{
            category = $_.CategoryInfo.Category.ToString()
            exception_type = $_.Exception.GetType().Name
            hresult = '0x{0:X8}' -f $_.Exception.HResult
        }
        if ($errorId.Success) { $firewallError['provider_hresult'] = $errorId.Groups[1].Value }
    }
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
    $report = if ($null -ne $verification) { $verification } else {
        @{
            status = 'failed'
            stage = $stage
            desktop = $desktop
            source_group_pin_verified = $sourceGroupPinVerified
            destination_group_pin_verified = $destinationGroupPinVerified
            native_edge_tab_transferred = $false
            native_edge_tab_status = $nativeStatus
            native_edge_default_tab_status = $defaultNativeStatus
        }
    }
    if ($null -ne $firewallError) { $report['firewall_error'] = $firewallError }
    if ($null -ne $astraLoadDiagnostic) { $report['astra_load_diagnostic'] = $astraLoadDiagnostic }
    $report | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'hosted-edge-result.json') -Encoding utf8
}
if ($null -eq $verification) { exit 1 }
Write-Host 'PASS  installed Microsoft Edge exported a selected workspace and Astra restored it'
exit 0
