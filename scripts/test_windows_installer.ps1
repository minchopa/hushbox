# Installs and removes target\release\hushbox-setup.exe for the current user and
# checks what it leaves. Meant for CI: it touches the real user folders.
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
$app = "$env:LOCALAPPDATA\Programs\Hushbox"
$menu = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Hushbox.lnk"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$quiet = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
function Check($name, $ok) { if ($ok) { "PASS  $name" } else { throw "FAIL  $name" } }
function Daemons { @(Get-Process hushbox-daemon -ErrorAction SilentlyContinue).Count }
function Install {
  $p = Start-Process target\release\hushbox-setup.exe -ArgumentList $quiet -Wait -PassThru
  Check "setup ends without an error" ($p.ExitCode -eq 0)
}

if (Test-Path $app) { throw "Hushbox is already installed here" }
Install
$found = (& "$app\hushbox-daemon.exe" --version | Out-String).Trim()
Check "the daemon is version $Version" ($found -eq "hushbox-daemon $Version")
Check "the viewer is there" (Test-Path "$app\hushbox-viewer.exe")
Check "the start menu has an entry" (Test-Path $menu)
$capabilities = (Get-ItemProperty HKCU:\Software\RegisteredApplications).Hushbox
$handler = (Get-ItemProperty "HKCU:\$capabilities\URLAssociations").mailto
$command = (Get-ItemProperty "HKCU:\Software\Classes\$handler\shell\open\command").'(default)'
Check "mail links go to the daemon" ($command -eq "`"$app\hushbox-daemon.exe`" `"%1`"")

Start-Process "$app\hushbox-daemon.exe" -ArgumentList '--mock'
Start-Sleep 3
Check "the daemon runs" ((Daemons) -eq 1)
Install
Check "installing again ends the running daemon" ((Daemons) -eq 0)
Start-Process "$app\hushbox-daemon.exe" -ArgumentList '--mock'
Start-Sleep 3
$p = Start-Process "$app\hushbox-daemon.exe" -ArgumentList '--quit' -Wait -PassThru
Check "--quit ends the running daemon" ($p.ExitCode -eq 0 -and (Daemons) -eq 0)
Start-Process "$app\hushbox-daemon.exe" -ArgumentList '--mock'
Start-Sleep 3
Set-ItemProperty $run Hushbox "`"$app\hushbox-daemon.exe`""

Start-Process "$app\unins000.exe" -ArgumentList $quiet -Wait
# The uninstaller goes on in a copy of itself.
for ($i = 0; $i -lt 40 -and (Test-Path $app); $i++) { Start-Sleep -Milliseconds 500 }
Check "removing ends the running daemon" ((Daemons) -eq 0)
Check "no program is left" (-not (Test-Path $app))
Check "no menu entry is left" (-not (Test-Path $menu))
Check "no mail handler is left" (-not (Test-Path "HKCU:\Software\Classes\$handler") -and -not (Test-Path "HKCU:\$capabilities"))
Check "no start at login is left" ($null -eq (Get-ItemProperty $run).Hushbox)
Check "no notification name is left" (-not (Test-Path HKCU:\Software\Classes\AppUserModelId\Hushbox.Daemon))
Check "a silent removal keeps sign-in and settings" (Test-Path "$env:APPDATA\hushbox")
