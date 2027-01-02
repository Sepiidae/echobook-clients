# Build the per-user MSI: build-msi.ps1 -Exe <echobook.exe> -OutDir <dir> [-Tag <v0.1.0>]
# Needs the WiX Toolset 7 CLI (`dotnet tool install --global wix --version "7.*"`, then
# `wix eula accept wix7`) and python3. The version comes from the workspace Cargo.toml.
# Writes <OutDir>/echobook-desktop-<Tag or v<version>>-windows-x86_64.msi and prints its path.
param(
  [Parameter(Mandatory)][string]$Exe,
  [Parameter(Mandatory)][string]$OutDir,
  [string]$Tag = ""
)
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$cargo = Get-Content (Join-Path $root "Cargo.toml") -Raw
if ($cargo -notmatch '(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)') { throw "no version in Cargo.toml" }
# MSI versions are numeric x.y.z; a -rc suffix in Cargo.toml is dropped.
$version = "$($Matches[1]).$($Matches[2]).$($Matches[3])"
if (-not $Tag) { $Tag = "v$version" }

New-Item -ItemType Directory -Force $OutDir | Out-Null
$work = Join-Path ([IO.Path]::GetTempPath()) ("echobook-msi-" + [guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
try {
  $ico = Join-Path $work "EchoBook.ico"
  python3 (Join-Path $PSScriptRoot "make_ico.py") $ico
  if ($LASTEXITCODE -ne 0) { throw "make_ico.py failed" }
  $msi = Join-Path (Resolve-Path $OutDir) "echobook-desktop-$Tag-windows-x86_64.msi"
  wix build (Join-Path $PSScriptRoot "EchoBook.wxs") -arch x64 -o $msi `
    -d "Version=$version" -d "ExePath=$(Resolve-Path $Exe)" -d "IconPath=$ico" `
    -d "LicensePath=$(Join-Path $root 'LICENSE')"
  if ($LASTEXITCODE -ne 0) { throw "wix build failed" }
  Write-Output $msi
} finally {
  Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
