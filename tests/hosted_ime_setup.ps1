# Called after the Python probe verifies the workflow, its artifact and the VM.
param(
    [Parameter(Mandatory)]
    [ValidateSet('LanguagePack', 'BasicTyping', 'Register')]
    [string]$Stage
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$phaseClock = [Diagnostics.Stopwatch]::StartNew()
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
# This Windows PowerShell child can inherit its module search path from the runner's pwsh shell.
$env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')
if ($env:ASTRA_DESKTOP_SCOPE -cne 'ime' -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:GITHUB_WORKFLOW_REF -cne 'FahadArfin/Astra-Browser/.github/workflows/windows-desktop.yml@refs/heads/main' -or
    $env:ImageOS -cnotin @('win25', 'win25-vs2026')) { throw 'Japanese IME setup requires the opt-in hosted Windows job.' }
[Console]::Error.WriteLine('Checking the disposable Server 2025 guest.')
$machine = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if ($machine.Manufacturer -cne 'Microsoft Corporation' -or $machine.Model -cne 'Virtual Machine' -or
    $machine.PartOfDomain -or $os.BuildNumber -cne '26100' -or $os.ProductType -ne 3 -or
    $identity.Name -ine "$($machine.Name)\runneradmin") { throw 'The hosted Windows VM is required.' }
# Windows PowerShell exports Get-FileHash as a function from this manifest.
Import-Module ([IO.Path]::Combine($env:PSModulePath, 'Microsoft.PowerShell.Utility\Microsoft.PowerShell.Utility.psd1'))

# These CAB extents are from the Server 2025 Languages and Optional Features ISO
# linked by https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2025.
# Pin each extent's size and digest to provision without a Windows Update scan.
$iso = 'https://software-static.download.prss.microsoft.com/dbazure/888969d5-f34g-4e03-ac9d-1f9786c66749/26100.1.240331-1435.ge_release_amd64fre_SERVER_LOF_PACKAGES_OEM.iso'
function Install-ImeCab {
    param([string]$Name, [long]$Offset, [long]$Length, [string]$Sha256)

    $scratch = Join-Path $env:RUNNER_TEMP ("astra-ime-" + [Guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Path $scratch
    $path = Join-Path $scratch $Name
    $output = Join-Path $scratch 'dism.stdout'
    $errors = Join-Path $scratch 'dism.stderr'
    $log = Join-Path $scratch 'dism.log'
    $range = "$Offset-$($Offset + $Length - 1)"
    try {
        [Console]::Error.WriteLine("Downloading $Name from the Microsoft Server 2025 ISO.")
        $status = & "$env:SystemRoot\System32\curl.exe" --disable --silent --show-error --fail --proto '=https' `
            --connect-timeout 15 --max-time 55 --max-filesize $Length --range $range `
            --output $path --write-out '%{http_code}' $iso
        if ($LASTEXITCODE -ne 0 -or $status -cne '206') {
            throw "Microsoft did not return the expected partial response for ${Name} (curl $LASTEXITCODE, HTTP $status)."
        }
        [Console]::Error.WriteLine("Verifying the exact CAB length and SHA-256 for $Name.")
        if ((Get-Item -LiteralPath $path).Length -ne $Length -or
            (Microsoft.PowerShell.Utility\Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ine $Sha256) {
            throw "The downloaded $Name failed verification."
        }
        # Leave time for the parent to collect diagnostics before its phase timeout.
        $serviceBudget = [Math]::Min(115000L, 170000L - $phaseClock.ElapsedMilliseconds)
        if ($serviceBudget -le 0) { throw "The phase deadline expired before servicing $Name." }
        [Console]::Error.WriteLine("Servicing the guest with the verified local CAB for $Name (${serviceBudget}ms limit).")
        $arguments = "/Online /English /Add-Package /PackagePath:`"$path`" /NoRestart /LogPath:`"$log`" /LogLevel:2"
        $dism = Start-Process -FilePath "$env:SystemRoot\System32\dism.exe" -ArgumentList $arguments `
            -RedirectStandardOutput $output -RedirectStandardError $errors -WindowStyle Hidden -PassThru
        try {
            if (-not $dism.WaitForExit([int]$serviceBudget)) {
                if (-not $dism.HasExited) { $dism.Kill() }
                throw "DISM timed out servicing $Name."
            }
            if ($dism.ExitCode -eq 3010) { throw "Installing $Name requires restarting the hosted VM." }
            if ($dism.ExitCode -ne 0) { throw "DISM failed servicing $Name (exit $($dism.ExitCode))." }
        } catch {
            foreach ($diagnostic in @($output, $errors, $log)) {
                $tail = Get-Content -LiteralPath $diagnostic -Tail 8 -ErrorAction SilentlyContinue
                if ($tail) { [Console]::Error.WriteLine(($tail -join [Environment]::NewLine)) }
            }
            throw
        } finally {
            $dism.Dispose()
        }
    } finally {
        Remove-Item -LiteralPath $path, $output, $errors, $log, "$log.bak" -Force -ErrorAction SilentlyContinue
        try { [IO.Directory]::Delete($scratch) } catch [IO.IOException] {}
    }
}

if ($Stage -eq 'LanguagePack') {
    $languagePackage = 'Microsoft-Windows-Server-LanguagePack-Package~31bf3856ad364e35~amd64~ja-JP~10.0.26100.1'
    [Console]::Error.WriteLine('Querying installed packages for the Japanese language pack.')
    $languagePack = Get-WindowsPackage -Online | Where-Object {
        $_.PackageName -eq $languagePackage -and $_.PackageState -eq 'Installed'
    }
    if (-not $languagePack) {
        Install-ImeCab 'Microsoft-Windows-Server-Language-Pack_x64_ja-jp.cab' 5042982912 57264757 `
            '93b75570b55f7bcbe818972794a0dbc626f69fd9960a36e492d6aa5b957a66e8'
        [Console]::Error.WriteLine('Checking the Japanese language pack state after servicing.')
        if ((Get-WindowsPackage -Online -PackageName $languagePackage).PackageState -ne 'Installed') {
            throw 'Windows did not install the Japanese language pack.'
        }
    }
    @{ language_pack_installed = $true; language_pack_preinstalled = [bool]$languagePack } | ConvertTo-Json -Compress
    return
}

if ($Stage -eq 'BasicTyping') {
    $capability = 'Language.Basic~~~ja-JP~0.0.1.0'
    [Console]::Error.WriteLine('Querying the Japanese Basic Typing capability state.')
    $installed = (Get-WindowsCapability -Online -Name $capability).State -eq 'Installed'
    if (-not $installed) {
        Install-ImeCab 'Microsoft-Windows-LanguageFeatures-Basic-ja-jp-Package~31bf3856ad364e35~amd64~~.cab' `
            726542336 60590466 '1e2f24108e78da689d1a7607110e9c5bd564ec35119ba5e5b754cb8e059a385a'
        [Console]::Error.WriteLine('Checking the Japanese Basic Typing capability state after servicing.')
        if ((Get-WindowsCapability -Online -Name $capability).State -ne 'Installed') {
            throw 'Windows did not install Japanese Basic Typing.'
        }
    }
    @{ basic_typing_installed = $true; basic_typing_preinstalled = $installed } | ConvertTo-Json -Compress
    return
}

[Console]::Error.WriteLine('Registering and verifying the Microsoft Japanese IME for the hosted user.')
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
    input_method = $tip
} |
    ConvertTo-Json -Compress
