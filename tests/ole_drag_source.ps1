param(
    [Parameter(Mandatory)][ValidateSet('file', 'link')][string]$Kind,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{24}$')][string]$Nonce,
    [Parameter(Mandatory)][string]$Work,
    [Parameter(Mandatory)][ValidateRange(1, 65535)][int]$Port,
    [Parameter(Mandatory)][int]$X,
    [Parameter(Mandatory)][int]$Y
)

$ErrorActionPreference = 'Stop'
$repo = 'FahadArfin/Astra-Browser'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:GITHUB_REPOSITORY -cne $repo -or
    $env:GITHUB_WORKFLOW_REF -cne "$repo/.github/workflows/windows-desktop.yml@refs/heads/main" -or
    $env:GITHUB_JOB -cne 'desktop' -or $env:ASTRA_DESKTOP_SCOPE -cne 'foreground' -or
    $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:ImageOS -cne 'win22' -or
    $env:ASTRA_OLE_SOURCE_NONCE -cne $Nonce -or
    [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
    throw 'The drag source requires its hosted driver and a dedicated STA process.'
}

$workRoot = Get-Item -LiteralPath $Work
$tempRoot = Get-Item -LiteralPath ([IO.Path]::GetTempPath())
if (-not $workRoot.PSIsContainer -or $workRoot.Name -cnotmatch '^astra-wizard-[a-z0-9_]+$' -or
    $workRoot.Parent.FullName -ine $tempRoot.FullName.TrimEnd([IO.Path]::DirectorySeparatorChar) -or
    ($workRoot.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'Unexpected drag fixture directory.'
}

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$data = New-Object Windows.Forms.DataObject
$linkStream = $null
if ($Kind -ceq 'file') {
    $path = Join-Path $workRoot.FullName "astra-drop-$Nonce.txt"
    $file = Get-Item -LiteralPath $path
    if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $file.Length -ne (11 + $Nonce.Length) -or
        [IO.File]::ReadAllText($file.FullName) -cne "astra-drop-$Nonce") {
        throw 'The generated file fixture changed.'
    }
    $data.SetData([Windows.Forms.DataFormats]::FileDrop, $false, [string[]]@($file.FullName))
    $allowed = [Windows.Forms.DragDropEffects]::Copy
} else {
    $url = "https://127.0.0.1:$Port/dropped/$Nonce"
    $units = [Text.Encoding]::Unicode.GetBytes($url + [char]0)
    $linkStream = [IO.MemoryStream]::new($units, $false)
    $data.SetData('UniformResourceLocatorW', $false, $linkStream)
    $allowed = [Windows.Forms.DragDropEffects]::Link
}

$startPath = Join-Path $workRoot.FullName "$Kind-started"
$feedbackPath = Join-Path $workRoot.FullName "$Kind-feedback"
$resultPath = Join-Path $workRoot.FullName "$Kind-result"
$form = New-Object Windows.Forms.Form
$form.StartPosition = 'Manual'
$form.Location = [Drawing.Point]::new($X, $Y)
$form.ClientSize = [Drawing.Size]::new(220, 95)
$form.FormBorderStyle = 'FixedToolWindow'
$form.ShowInTaskbar = $false
$form.TopMost = $true
$form.Text = "Astra OLE source $Kind $Nonce"
$form.BackColor = [Drawing.Color]::SteelBlue

$form.Add_MouseDown({
    param($window, $mouse)
    if ($mouse.Button -ne [Windows.Forms.MouseButtons]::Left -or [IO.File]::Exists($startPath)) {
        return
    }
    [IO.File]::WriteAllText($startPath, [string]$PID)
    # The WinForms control enters OLE DoDragDrop on this independent STA.
    $effect = $window.DoDragDrop($data, $allowed)
    [IO.File]::WriteAllText($resultPath, [string][int]$effect)
    $window.Close()
})
$form.Add_GiveFeedback({
    param($window, $feedback)
    $effect = $feedback.Effect -band $allowed
    if ($effect -ne [Windows.Forms.DragDropEffects]::None -and -not [IO.File]::Exists($feedbackPath)) {
        [IO.File]::WriteAllText($feedbackPath, [string][int]$effect)
    }
})
try {
    [Windows.Forms.Application]::Run($form)
    if (-not [IO.File]::Exists($resultPath)) { throw 'The source closed before OLE returned.' }
} finally {
    $form.Dispose()
    if ($null -ne $linkStream) { $linkStream.Dispose() }
}
