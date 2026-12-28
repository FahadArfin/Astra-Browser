param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('elevated', 'restore', 'resolution')]
    [string]$Mode,
    [ValidateSet('125', '150')]
    [int]$PreferredScale = 150,
    [int]$Width,
    [int]$Height
)

$ErrorActionPreference = 'Stop'
$trustedWorkflow = 'FahadArfin/Astra-Browser/.github/workflows/windows-desktop.yml@refs/heads/main'
if ($env:ASTRA_DESKTOP_SCOPE -cne 'display' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:RUNNER_OS -cne 'Windows' -or $env:RUNNER_ARCH -cne 'X64' -or $env:ImageOS -cne 'win22' -or
    $env:GITHUB_ACTIONS -cne 'true' -or $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or
    $env:GITHUB_REF -cne 'refs/heads/main' -or $env:GITHUB_REPOSITORY -cne 'FahadArfin/Astra-Browser' -or
    $env:GITHUB_WORKFLOW_REF -cne $trustedWorkflow -or
    $env:GITHUB_SHA -cnotmatch '^[a-f0-9]{40}$' -or $env:GITHUB_WORKFLOW_SHA -cne $env:GITHUB_SHA -or
    $env:ASTRA_BUILD_SHA256 -cnotmatch '^[a-f0-9]{64}$' -or
    (Get-ItemPropertyValue 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' CurrentBuildNumber) -cne '20348' -or
    (Get-Process -Id $PID).SessionId -eq 0) {
    throw 'Display scaling requires the opt-in GitHub-hosted Windows Server 2022 desktop.'
}

if ($Mode -eq 'resolution') {
    if ($Width -lt 640 -or $Width -gt 7680 -or $Height -lt 480 -or $Height -gt 4320) {
        throw 'The requested hosted test resolution is outside the supported bounds.'
    }
    Set-DisplayResolution -Width $Width -Height $Height -Force
    exit 0
}

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [Windows.Automation.AutomationElement]::RootElement
$descendants = [Windows.Automation.TreeScope]::Descendants
$children = [Windows.Automation.TreeScope]::Children
$processProperty = [Windows.Automation.AutomationElement]::ProcessIdProperty
$typeProperty = [Windows.Automation.AutomationElement]::ControlTypeProperty
$combos = [Windows.Automation.PropertyCondition]::new(
    $typeProperty, [Windows.Automation.ControlType]::ComboBox
)
$listItems = [Windows.Automation.PropertyCondition]::new(
    $typeProperty, [Windows.Automation.ControlType]::ListItem
)
$session = (Get-Process -Id $PID).SessionId

function Find-ScaleControl {
    $settings = @(Get-Process -Name 'SystemSettings' -ErrorAction SilentlyContinue |
        Where-Object SessionId -eq $session)
    if ($settings.Count -ne 1) { return }

    $processMatch = [Windows.Automation.PropertyCondition]::new($processProperty, $settings[0].Id)
    $scaleMatch = [Windows.Automation.AndCondition]::new([Windows.Automation.Condition[]]@($processMatch, $combos))
    $frames = $root.FindAll($children, [Windows.Automation.Condition]::TrueCondition)
    $frameHostIds = @(Get-Process -Name 'ApplicationFrameHost' -ErrorAction SilentlyContinue |
        Where-Object SessionId -eq $session | Select-Object -ExpandProperty Id)
    foreach ($frame in $frames) {
        if ($frame.Current.ProcessId -ne $settings[0].Id -and $frame.Current.ProcessId -notin $frameHostIds) {
            continue
        }
        foreach ($combo in $frame.FindAll($descendants, $scaleMatch)) {
            if ($combo.Current.IsEnabled -and
                ($combo.Current.AutomationId -match '^SystemSettings_Display_.*(?:Dpi|Scale)' -or
                 $combo.Current.Name -match '^(?:Scale|Change the size of text, apps,? and other items)(?:$|[, :])')) {
                $combo
            }
        }
    }
}

Start-Process 'ms-settings:display'
$deadline = [Diagnostics.Stopwatch]::StartNew()
do {
    try {
        $controls = @(Find-ScaleControl)
    } catch [Windows.Automation.ElementNotAvailableException] {
        # Settings may replace its visual tree while the Display page loads.
        $controls = @()
    }
    if ($controls.Count -gt 1) { throw 'Windows exposed more than one Display scale control.' }
    if ($controls.Count -eq 1) { break }
    Start-Sleep -Milliseconds 250
} while ($deadline.Elapsed.TotalSeconds -lt 12)
if ($controls.Count -ne 1) { throw 'Windows Settings exposes no enabled Display scale control.' }

$scale = $controls[0]
$expand = $scale.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern)
$expand.Expand()
$candidates = if ($Mode -eq 'restore') { @(100) } elseif ($PreferredScale -eq 125) { @(125, 150) } else { @(150, 125) }
$deadline.Restart()
do {
    $options = @($scale.FindAll($descendants, $listItems) |
        Where-Object { $_.Current.IsEnabled -and $_.Current.ProcessId -eq $scale.Current.ProcessId })
    foreach ($candidate in $candidates) {
        $matches = @($options | Where-Object { $_.Current.Name -match "^$candidate%(?: \(Recommended\))?$" })
        if ($matches.Count -gt 1) { throw "Windows exposed duplicate Display scale options for $candidate%." }
        if ($matches.Count -eq 1) {
            $selection = $matches[0].GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern)
            $selection.Select()
            [Console]::WriteLine($candidate)
            exit 0
        }
    }
    Start-Sleep -Milliseconds 200
} while ($deadline.Elapsed.TotalSeconds -lt 3)
throw 'Windows Settings does not offer a requested scale option.'
