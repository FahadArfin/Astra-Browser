# Called after the Python probe verifies the workflow, its artifact and the VM.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:ASTRA_DESKTOP_SCOPE -cne 'ime' -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:GITHUB_WORKFLOW_REF -cne 'FahadArfin/Astra-Browser/.github/workflows/windows-desktop.yml@refs/heads/main' -or
    $env:ImageOS -cnotin @('win25', 'win25-vs2026')) { throw 'Japanese IME setup requires the opt-in hosted Windows job.' }
$machine = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if ($machine.Manufacturer -cne 'Microsoft Corporation' -or $machine.Model -cne 'Virtual Machine' -or
    $machine.PartOfDomain -or $os.BuildNumber -cne '26100' -or $os.ProductType -ne 3 -or
    $identity.Name -ine "$($machine.Name)\runneradmin") { throw 'The hosted Windows VM is required.' }

# Server 2025 supports provisioning the language pack through Windows Update.
# Install Basic Typing explicitly so the check can identify which prerequisite failed.
$installedLanguages = Get-InstalledLanguage
$languagePack = $installedLanguages | Where-Object { $_.LanguageId -eq 'ja-JP' -and $_.LanguagePacks -match 'LpCab' }
if (-not $languagePack) {
    Install-Language -Language 'ja-JP' -ExcludeFeatures -WarningAction SilentlyContinue | Out-Null
    $installedLanguages = Get-InstalledLanguage
    $languagePack = $installedLanguages | Where-Object { $_.LanguageId -eq 'ja-JP' -and $_.LanguagePacks -match 'LpCab' }
    if (-not $languagePack) { throw 'Windows did not install the Japanese language pack.' }
}

$capability = 'Language.Basic~~~ja-JP~0.0.1.0'
$installed = (Get-WindowsCapability -Online -Name $capability).State -eq 'Installed'
if (-not $installed) {
    $result = Add-WindowsCapability -Online -Name $capability
    if ($result.RestartNeeded -or (Get-WindowsCapability -Online -Name $capability).State -ne 'Installed') {
        throw 'Japanese Basic Typing is unavailable without restarting this Windows image.'
    }
}

$tip = '0411:{03B5835F-F03C-411B-9CE2-AA23E1171E36}{A76C93D9-5523-4E90-AAFA-4DB112F9AC76}'
$languages = Get-WinUserLanguageList
$japanese = $languages | Where-Object LanguageTag -eq 'ja-JP' | Select-Object -First 1
$register = -not $japanese -or $tip -notin $japanese.InputMethodTips
if (-not $japanese) {
    $japanese = (New-WinUserLanguageList -Language 'ja-JP')[0]
    $languages.Add($japanese)
}
if ($tip -notin $japanese.InputMethodTips) { $japanese.InputMethodTips.Add($tip) }
if ($register) { Set-WinUserLanguageList -LanguageList $languages -Force -WarningAction SilentlyContinue }

# The cmdlet emits its language list as one object. The variable pipeline enumerates it.
$confirmedLanguages = Get-WinUserLanguageList
$confirmed = $confirmedLanguages | Where-Object LanguageTag -eq 'ja-JP' | Select-Object -First 1
if (-not $confirmed -or $tip -notin $confirmed.InputMethodTips) {
    $observed = if ($confirmed) { $confirmed.InputMethodTips -join ', ' } else { 'ja-JP absent' }
    throw "Windows did not register the Microsoft Japanese IME after provisioning the language pack and Basic Typing. Observed: $observed"
}
$session = (Get-Process -Id $PID).SessionId
if (-not (Get-Process -Name ctfmon -ErrorAction SilentlyContinue | Where-Object SessionId -eq $session)) {
    Start-Process -FilePath "$env:SystemRoot\System32\ctfmon.exe" -WindowStyle Hidden
}
[pscustomobject]@{
    language_pack_installed = $true
    basic_typing_installed = $true
    basic_typing_preinstalled = $installed
    input_method = $tip
} |
    ConvertTo-Json -Compress
