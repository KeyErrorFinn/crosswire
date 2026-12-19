# Builds the Windows installer (NSIS) for Crosswire, including the virtual camera and firewall rule.
# Run from a normal (non-admin) PowerShell:   .\scripts\build-installer.ps1
# Output: target\release\bundle\nsis\Crosswire_<version>_x64-setup.exe
# Compatible with Windows PowerShell 5.1. Needs Node.js (for npx) and internet access the first time
# (downloads the Tauri CLI and the NSIS tool).
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)

# The installer bundles the virtual camera DLL.
cargo build --release -p crosswire-vcam
if ($LASTEXITCODE -ne 0) { throw "virtual camera build failed" }

npx --yes "@tauri-apps/cli@2" build --config src-tauri/installer.conf.json --bundles nsis
if ($LASTEXITCODE -ne 0) { throw "installer build failed" }

Get-ChildItem "target\release\bundle\nsis\*.exe" | Select-Object Name, Length, LastWriteTime
