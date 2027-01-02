# Install, check and uninstall the MSI for the current user: smoke-test-msi.ps1 -Msi <file>
# Meant for a CI runner: it changes the user's Programs folder and Start menu.
param([Parameter(Mandatory)][string]$Msi)
$ErrorActionPreference = "Stop"
$Msi = (Resolve-Path $Msi).Path
$installDir = Join-Path $env:LOCALAPPDATA "Programs\EchoBook"
$shortcut = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\EchoBook\EchoBook.lnk"
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall"

function Invoke-Msi($arguments, $log) {
  $p = Start-Process msiexec.exe -ArgumentList ($arguments + @("/qn", "/norestart", "/l*v", "`"$log`"")) -Wait -PassThru
  if ($p.ExitCode -ne 0) { Get-Content $log -Tail 60; throw "msiexec $($arguments -join ' ') exited $($p.ExitCode)" }
}
function Assert($ok, $what) { if (-not $ok) { throw "check failed: $what" } ; Write-Host "ok: $what" }
function Entry { Get-ChildItem $uninstallKey | Get-ItemProperty | Where-Object { $_.DisplayName -eq "EchoBook" } }

Invoke-Msi @("/i", "`"$Msi`"") (Join-Path $env:RUNNER_TEMP "msi-install.log")
Assert (Test-Path (Join-Path $installDir "echobook.exe")) "echobook.exe installed under LocalAppData\Programs"
Assert (Test-Path $shortcut) "Start menu shortcut exists"
Assert ($null -ne (Entry)) "uninstall entry (Apps and features) exists"
# Installing the same package again must not fail or duplicate it (upgrade path).
Invoke-Msi @("/i", "`"$Msi`"") (Join-Path $env:RUNNER_TEMP "msi-reinstall.log")
Assert (@(Entry).Count -eq 1) "one uninstall entry after a second install"

Invoke-Msi @("/x", "`"$Msi`"") (Join-Path $env:RUNNER_TEMP "msi-uninstall.log")
Assert (-not (Test-Path $installDir)) "install folder removed"
Assert (-not (Test-Path $shortcut)) "Start menu shortcut removed"
Assert ($null -eq (Entry)) "uninstall entry removed"
