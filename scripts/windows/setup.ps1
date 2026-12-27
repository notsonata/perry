<#
Installs Perry for the current user, updates it, or removes it. Windows PowerShell 5.1, not elevated.

  scripts\windows\setup.ps1                     install or update from target\release
  scripts\windows\setup.ps1 -From <folder>      ... from another build folder
  scripts\windows\setup.ps1 -RemoveTestRules    ... and remove the firewall rules that Windows
                                                made for test programs (lan_mouse-<hash>.exe)
  scripts\windows\setup.ps1 -Uninstall          remove Perry; settings and pairing are kept

Perry goes to %LOCALAPPDATA%\Programs\Perry, with an entry in the Start menu and in Settings > Apps.
Windows asks once for approval when the firewall rule has to change. Without it nothing is changed.
#>
[CmdletBinding()]
param(
    [string]$From,
    [switch]$RemoveTestRules,
    [switch]$Uninstall,
    # do not ask before removing
    [switch]$Quiet
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$Target = Join-Path $env:LOCALAPPDATA 'Programs\Perry'
$Exe = Join-Path $Target 'perry.exe'
$Daemon = Join-Path $Target 'lan-mouse.exe'
$Setup = Join-Path $Target 'setup.ps1'
$Shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Perry.lnk'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$AppKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Perry'
$RuleName = 'Perry-UDP-In'
$Helper = Join-Path $env:ProgramFiles 'Perry\perry-input-helper.exe'
$CameraKey = 'HKLM:\Software\Classes\CLSID\{01E10D67-13D3-4709-9209-8F19D148EFAB}'

function Test-Elevated {
    $user = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    $user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function ConvertTo-Literal([string]$text) { "'" + $text.Replace("'", "''") + "'" }

# Runs the commands with one approval prompt. They are passed on the command line and not as a
# file, which another program could change while the prompt is open.
function Invoke-Elevated([string]$commands) {
    $script = "`$ErrorActionPreference = 'Stop'; try { $commands; exit 0 } catch { exit 1 }"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($script))
    try {
        $process = Start-Process powershell.exe -Verb RunAs -WindowStyle Hidden -Wait -PassThru `
            -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded
    } catch {
        throw "The approval was declined, or nobody answered it: $_"
    }
    if ($process.ExitCode -ne 0) { throw "The approved step failed (exit code $($process.ExitCode))." }
}

# Every copy of Perry that runs. The helper for UAC prompts is a service of its own.
function Stop-Perry {
    # the tray first, or it starts the service again
    foreach ($name in 'perry', 'lan-mouse') {
        Get-Process -Name $name -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    for ($i = 0; $i -lt 50; $i++) {
        if (-not (Get-Process -Name 'perry', 'lan-mouse' -ErrorAction SilentlyContinue)) { return }
        Start-Sleep -Milliseconds 100
    }
    throw 'Perry does not stop.'
}

function Get-Program($rule) { ($rule | Get-NetFirewallApplicationFilter).Program }

function Test-Rule {
    $rule = Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue
    if (-not $rule) { return $false }
    $port = $rule | Get-NetFirewallPortFilter
    $address = $rule | Get-NetFirewallAddressFilter
    "$($rule.Enabled)" -eq 'True' -and "$($rule.Action)" -eq 'Allow' -and "$($rule.Profile)" -eq 'Any' -and
        (Get-Program $rule) -eq $Daemon -and "$($port.Protocol)" -eq 'UDP' -and
        "$($port.LocalPort)" -eq '4242' -and "$($address.RemoteAddress)" -eq 'LocalSubnet'
}

# The rules to remove: those of Perry for another folder, and on request those of test programs.
function Get-OldRules {
    foreach ($rule in Get-NetFirewallRule -Direction Inbound) {
        if ($rule.Name -eq $RuleName) { continue }
        $isPerry = $rule.DisplayName -like 'Perry (lan-mouse)*'
        $isTest = $RemoveTestRules -and $rule.Name -like '*Query User{*' -and $rule.Name -like '*lan_mouse-*'
        if (-not ($isPerry -or $isTest)) { continue }
        $program = Get-Program $rule
        $leaf = Split-Path $program -Leaf
        if (($isPerry -and $leaf -eq 'lan-mouse.exe') -or
            ($isTest -and $leaf -match '^lan_mouse-[0-9a-f]{16}(\.exe)?$')) {
            [pscustomobject]@{
                Name = $rule.Name; DisplayName = $rule.DisplayName; Program = $program
                Action = "$($rule.Action)"; Profile = "$($rule.Profile)"
                Protocol = "$(($rule | Get-NetFirewallPortFilter).Protocol)"
                LocalPort = "$(($rule | Get-NetFirewallPortFilter).LocalPort)"
                RemoteAddress = "$(($rule | Get-NetFirewallAddressFilter).RemoteAddress)"
            }
        }
    }
}

function Update-Firewall {
    $old = @(Get-OldRules)
    $isCurrent = Test-Rule
    if ($isCurrent -and $old.Count -eq 0) { return }
    if ($old.Count -gt 0) {
        $backup = Join-Path $env:LOCALAPPDATA "Perry\firewall-rules-removed-$(Get-Date -Format yyyyMMdd-HHmmss).json"
        New-Item -ItemType Directory -Force (Split-Path $backup) | Out-Null
        ConvertTo-Json -InputObject $old | Set-Content -Encoding UTF8 $backup
        Write-Host "Firewall rules to remove: $($old.Count), listed in $backup"
    }
    $commands = @()
    if (-not $isCurrent) {
        $commands += "Remove-NetFirewallRule -Name '$RuleName' -ErrorAction SilentlyContinue"
        # only devices in the same network, and they still have to be paired
        $commands += "New-NetFirewallRule -Name '$RuleName' -DisplayName 'Perry' -Description 'Lets paired computers in the same network connect.' -Direction Inbound -Protocol UDP -LocalPort 4242 -RemoteAddress LocalSubnet -Profile Any -Action Allow -Program $(ConvertTo-Literal $Daemon) | Out-Null"
    }
    foreach ($rule in $old) {
        # these names go on with the path of the program, too long for 20 of them
        $name = $rule.Name -replace '^((TCP|UDP) Query User\{[0-9A-Fa-f-]{36}\}).*$', '$1*'
        $commands += "Remove-NetFirewallRule -Name $(ConvertTo-Literal $name)"
    }
    Write-Host 'Windows asks for approval now (firewall) ...'
    Invoke-Elevated ($commands -join '; ')
    if (-not (Test-Rule)) { throw 'The firewall rule is not there.' }
}

function Install-Perry {
    if (-not $From) { $script:From = Join-Path $PSScriptRoot '..\..\target\release' }
    $source = (Resolve-Path $From).Path
    if ($source.TrimEnd('\') -eq $Target) { throw 'This is the installed copy. Pass a build folder with -From.' }
    $files = @('perry.exe', 'lan-mouse.exe')
    foreach ($file in $files) {
        if (-not (Test-Path (Join-Path $source $file) -PathType Leaf)) { throw "$file is not in $source" }
    }
    # optional: for the menu item about UAC prompts, and for the virtual camera. Both are only
    # installed from within Perry.
    foreach ($file in 'perry-input-helper.exe', 'perry_camera.dll') {
        if (Test-Path (Join-Path $source $file)) { $files += $file }
    }

    New-Item -ItemType Directory -Force $Target | Out-Null
    foreach ($file in $files) { Copy-Item (Join-Path $source $file) (Join-Path $Target "$file.new") -Force }
    try { Update-Firewall } catch {
        foreach ($file in $files) { Remove-Item (Join-Path $Target "$file.new") -Force }
        throw
    }

    Stop-Perry
    $moved = @()
    try {
        foreach ($file in $files) {
            $path = Join-Path $Target $file
            Remove-Item "$path.old" -Force -ErrorAction SilentlyContinue
            if (Test-Path $path) { Move-Item $path "$path.old" }
            $moved += $path
            Move-Item "$path.new" $path
        }
    } catch {
        foreach ($path in $moved) {
            if (Test-Path "$path.old") { Move-Item "$path.old" $path -Force }
        }
        if (Test-Path $Exe) { Start-Process explorer.exe -ArgumentList "`"$Exe`"" }
        throw
    }
    # Perry was stopped, so it has to start again whatever happens to the rest
    try { Register-Perry } finally {
        # by the Explorer, so that it does not belong to this terminal
        Start-Process explorer.exe -ArgumentList "`"$Exe`""
    }
    Write-Host "Perry is installed in $Target"
}

# What Windows shows of it: the Start menu, launch at login, Settings > Apps.
function Register-Perry {
    if ($PSCommandPath -ne $Setup) { Copy-Item $PSCommandPath $Setup -Force }

    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($Shortcut)
    $link.TargetPath = $Exe
    $link.WorkingDirectory = $Target
    $link.Description = 'Share the mouse and keyboard with another computer'
    $link.Save()

    # launch at login stays as it was, but starts this copy
    $run = (Get-ItemProperty $RunKey).PSObject.Properties['Perry']
    if ($run) { Set-ItemProperty $RunKey -Name Perry -Value "`"$Exe`"" }

    $remove = "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$Setup`" -Uninstall"
    # not -Exclude: without a wildcard in the path, Windows PowerShell 5.1 then returns nothing
    $size = (Get-ChildItem $Target -File | Where-Object Name -notlike '*.old' | Measure-Object Length -Sum).Sum
    New-Item $AppKey -Force | Out-Null
    $values = @{
        DisplayName = 'Perry'; DisplayVersion = (Get-Item $Exe).VersionInfo.ProductVersion
        DisplayIcon = $Exe; Publisher = 'Perry'; InstallLocation = $Target
        URLInfoAbout = 'https://github.com/notsonata/perry'
        UninstallString = $remove; QuietUninstallString = "$remove -Quiet"
    }
    foreach ($name in $values.Keys) { Set-ItemProperty $AppKey -Name $name -Value "$($values[$name])" }
    foreach ($name in 'NoModify', 'NoRepair') { Set-ItemProperty $AppKey -Name $name -Value 1 -Type DWord }
    Set-ItemProperty $AppKey -Name EstimatedSize -Value ([int]($size / 1KB)) -Type DWord
}

function Uninstall-Perry {
    Add-Type -AssemblyName System.Windows.Forms
    if (-not $Quiet) {
        $answer = [Windows.Forms.MessageBox]::Show(
            'Remove Perry from this computer? Your settings and paired computers are kept.', 'Perry', 'YesNo', 'Question')
        if ($answer -ne 'Yes') { return }
    }
    $commands = @()
    if (Get-NetFirewallRule -Name $RuleName -ErrorAction SilentlyContinue) {
        $commands += "Remove-NetFirewallRule -Name '$RuleName'"
    }
    if (Test-Path $Helper) {
        $commands += "& $(ConvertTo-Literal $Helper) uninstall; if (`$LASTEXITCODE -ne 0) { throw 'helper' }"
    }
    if (Test-Path $CameraKey) {
        # its own copy, which only administrators can change
        $library = (Get-ItemProperty "$CameraKey\InprocServer32").'(default)'
        # which may be gone; then there is only the entry
        $commands += "if (-not (Test-Path $(ConvertTo-Literal $library))) { Remove-Item '$CameraKey' -Recurse } else { `$p = Start-Process regsvr32.exe -Wait -PassThru -ArgumentList '/s', '/u', $(ConvertTo-Literal "`"$library`""); if (`$p.ExitCode -ne 0) { throw 'camera' } }"
        # it cannot remove itself while it runs, only rename
        $folder = Split-Path $library
        $commands += "Remove-Item $(ConvertTo-Literal (Join-Path $folder 'perry_camera*')) -Force -ErrorAction SilentlyContinue"
        $commands += "if ((Test-Path $(ConvertTo-Literal $folder)) -and -not (Get-ChildItem $(ConvertTo-Literal $folder) -Force)) { Remove-Item $(ConvertTo-Literal $folder) }"
    }
    if ($commands.Count -gt 0) {
        try { Invoke-Elevated ($commands -join '; ') } catch {
            if (-not $Quiet) { [void][Windows.Forms.MessageBox]::Show("Perry was not removed. $_", 'Perry', 'OK', 'Warning') }
            throw
        }
    }
    Stop-Perry
    $run = (Get-ItemProperty $RunKey).PSObject.Properties['Perry']
    if ($run -and "$($run.Value)".Trim('"') -eq $Exe) { Remove-ItemProperty $RunKey -Name Perry }
    Remove-Item $Shortcut -Force -ErrorAction SilentlyContinue
    # only what was put there
    foreach ($file in 'perry.exe', 'lan-mouse.exe', 'perry-input-helper.exe', 'perry_camera.dll') {
        foreach ($suffix in '', '.old', '.new') {
            Remove-Item (Join-Path $Target "$file$suffix") -Force -ErrorAction SilentlyContinue
        }
    }
    Remove-Item $Setup -Force -ErrorAction SilentlyContinue
    if (-not (Get-ChildItem $Target -Force)) { Set-Location $env:TEMP; Remove-Item $Target }
    Remove-Item $AppKey -Recurse
    if (-not $Quiet) { [void][Windows.Forms.MessageBox]::Show('Perry was removed.', 'Perry') }
}

if (Test-Elevated) { throw 'Run this without administrator rights. Windows asks for approval when it is needed.' }
if ($Uninstall) { Uninstall-Perry } else { Install-Perry }
