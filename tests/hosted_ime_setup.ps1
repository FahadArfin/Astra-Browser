# Called after the Python probe verifies the workflow, its artifact and the VM.
param(
    [Parameter(Mandatory)]
    [ValidateSet('BasicTyping', 'Register')]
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

# The Basic Typing CAB extent is from the Server 2025 Languages and Optional Features ISO
# linked by https://www.microsoft.com/en-us/evalcenter/evaluate-windows-server-2025.
# Pin its size and digest to provision without a Windows Update scan.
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
        $serviceBudget = [Math]::Min(360000L, 375000L - $phaseClock.ElapsedMilliseconds)
        if ($serviceBudget -le 0) { throw "The phase deadline expired before servicing $Name." }
        [Console]::Error.WriteLine("Servicing the guest with the verified local CAB for $Name (${serviceBudget}ms limit).")
        # Basic Typing is a monolithic language capability. Use the verified
        # local source only, including when DISM looks for dependencies.
        # https://learn.microsoft.com/windows-hardware/manufacture/desktop/dism-capabilities-package-servicing-command-line-options
        $arguments = "/Online /English /Add-Capability /CapabilityName:Language.Basic~~~ja-JP~0.0.1.0 /Source:`"$scratch`" /LimitAccess /NoRestart /LogPath:`"$log`" /LogLevel:2"
        # Windows PowerShell can lose the exit code of a redirected
        # Start-Process child. Keep the original process handle until the
        # code and both streams have been read. Drain both streams together.
        $dism = New-Object System.Diagnostics.Process
        $dism.StartInfo.FileName = "$env:SystemRoot\System32\dism.exe"
        $dism.StartInfo.Arguments = $arguments
        $dism.StartInfo.UseShellExecute = $false
        $dism.StartInfo.CreateNoWindow = $true
        $dism.StartInfo.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
        $dism.StartInfo.RedirectStandardOutput = $true
        $dism.StartInfo.RedirectStandardError = $true
        try {
            if (-not $dism.Start()) { throw "Could not start servicing $Name." }
            $readOutput = $dism.StandardOutput.ReadToEndAsync()
            $readErrors = $dism.StandardError.ReadToEndAsync()
            if (-not $dism.WaitForExit([int]$serviceBudget)) {
                if (-not $dism.HasExited) { $dism.Kill() }
                throw "DISM timed out servicing $Name."
            }
            if (-not ($readOutput.Wait(2000) -and $readErrors.Wait(2000))) {
                throw "Timed out draining the servicing logs for $Name."
            }
            [IO.File]::WriteAllText($output, $readOutput.Result)
            [IO.File]::WriteAllText($errors, $readErrors.Result)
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
$languageId = [uint16]0x0411
$serviceId = [guid]'03B5835F-F03C-411B-9CE2-AA23E1171E36'
$profileId = [guid]'A76C93D9-5523-4E90-AAFA-4DB112F9AC76'
$tip = ('{0:X4}:{1:B}{2:B}' -f $languageId, $serviceId, $profileId).ToUpperInvariant()
$retained = $false
try {
    # The cmdlet emits its language list as one object. The variable pipeline enumerates it.
    $languages = Get-WinUserLanguageList
    $japanese = $languages | Where-Object LanguageTag -eq 'ja-JP' | Select-Object -First 1
    if (-not $japanese -or $tip -notin $japanese.InputMethodTips) {
        if (-not $japanese) {
            $japanese = (New-WinUserLanguageList -Language 'ja-JP')[0]
            $languages.Add($japanese)
        }
        if ($tip -notin $japanese.InputMethodTips) { $japanese.InputMethodTips.Add($tip) }
        Set-WinUserLanguageList -LanguageList $languages -Force -WarningAction SilentlyContinue
    }
    $confirmedLanguages = Get-WinUserLanguageList
    $confirmed = $confirmedLanguages | Where-Object LanguageTag -eq 'ja-JP' | Select-Object -First 1
    $retained = $confirmed -and $tip -in $confirmed.InputMethodTips
} catch {
    [Console]::Error.WriteLine("The user language cmdlets could not register the exact TIP: $($_.Exception.Message)")
}

# Use TSF's enabled flag to verify the exact profile. A Japanese language list
# entry or an installed-but-disabled text service cannot satisfy this check.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class AstraHostedImeProfile
{
    private const uint InputProcessor = 1;
    private const uint Enabled = 2;
    private static readonly Guid InputProcessorProfilesClass = new Guid("33c53a50-f456-4884-b049-85fd643ecfed");

    [StructLayout(LayoutKind.Sequential)]
    private struct Profile
    {
        public uint Type;
        public ushort Language;
        public Guid Service;
        public Guid Id;
        public Guid Category;
        public IntPtr SubstituteLayout;
        public uint Capabilities;
        public IntPtr Layout;
        public uint Flags;
    }

    // Interface prefix in the order declared by the Windows SDK's msctf.h.
    [ComImport, Guid("71c6e74c-0f28-11d8-a82a-00065b84435c")]
    [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface InputProcessorProfileManager
    {
        [PreserveSig]
        int ActivateProfile(uint type, ushort language, ref Guid service, ref Guid profile, IntPtr layout, uint flags);
        [PreserveSig]
        int DeactivateProfile(uint type, ushort language, ref Guid service, ref Guid profile, IntPtr layout, uint flags);
        [PreserveSig]
        int GetProfile(uint type, ushort language, ref Guid service, ref Guid profile, IntPtr layout, out Profile result);
    }

    [DllImport("input.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool InstallLayoutOrTip(string tip, uint flags);

    public static bool EnableForCurrentUser(string tip)
    {
        // Flags 0 enables the profile and applies it to the current session.
        return InstallLayoutOrTip(tip, 0);
    }

    public static bool IsEnabled(ushort language, Guid service, Guid profile)
    {
        var manager = (InputProcessorProfileManager)Activator.CreateInstance(
            Type.GetTypeFromCLSID(InputProcessorProfilesClass, true));
        try
        {
            Profile result;
            return manager.GetProfile(InputProcessor, language, ref service, ref profile, IntPtr.Zero, out result) == 0
                && result.Type == InputProcessor && result.Language == language
                && result.Service == service && result.Id == profile && (result.Flags & Enabled) != 0;
        }
        finally
        {
            Marshal.ReleaseComObject(manager);
        }
    }
}
'@

$registration = 'WinUserLanguageList'
if (-not $retained -or -not [AstraHostedImeProfile]::IsEnabled($languageId, $serviceId, $profileId)) {
    $registration = 'InstallLayoutOrTip'
    [Console]::Error.WriteLine('Enabling the exact Microsoft Japanese IME TIP through System32 Input.dll.')
    if (-not [AstraHostedImeProfile]::EnableForCurrentUser("0x$tip")) {
        throw 'InstallLayoutOrTip failed to enable the Microsoft Japanese IME.'
    }
    if (-not [AstraHostedImeProfile]::IsEnabled($languageId, $serviceId, $profileId)) {
        throw 'TSF did not report the exact Microsoft Japanese IME profile as enabled after provisioning Basic Typing.'
    }
}
$session = (Get-Process -Id $PID).SessionId
if (-not (Get-Process -Name ctfmon -ErrorAction SilentlyContinue | Where-Object SessionId -eq $session)) {
    Start-Process -FilePath "$env:SystemRoot\System32\ctfmon.exe" -WindowStyle Hidden
}
[pscustomobject]@{
    input_method = $tip
    input_method_registration = $registration
    input_method_verified_enabled = $true
} |
    ConvertTo-Json -Compress
