# Builds the Windows installer (NSIS) for Crosswire, including the virtual camera, VB-Audio's VB-CABLE package and
# the firewall rule.
# Run from a normal (non-admin) PowerShell:   .\scripts\build-installer.ps1
# Output: target\release\bundle\nsis\Crosswire_<version>_x64-setup.exe
# Compatible with Windows PowerShell 5.1. Needs Node.js (for npx) and internet access the first time
# (downloads the Tauri CLI, the NSIS tool and the VB-CABLE package).
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)

# The installer bundles the virtual camera DLL.
cargo build --release -p crosswire-vcam
if ($LASTEXITCODE -ne 0) { throw "virtual camera build failed" }

# The installer also carries VB-Audio's VB-CABLE driver package, unchanged, so the app can start VB-Audio's own setup
# when someone needs a virtual microphone. VB-Audio allows this as long as people can see it is theirs and can donate
# (https://vb-audio.com/Services/licensing.htm); the app and README say so. The file is pinned by its hash: if VB-Audio
# publishes a new pack, check it and update both lines.
$cableUrl = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip"
$cableSha256 = "BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90"
$cableDir = "target\vbcable"
$cableZip = Join-Path $cableDir "VBCABLE_Driver_Pack46.zip"
New-Item -ItemType Directory -Force $cableDir | Out-Null
if (-not (Test-Path $cableZip) -or (Get-FileHash $cableZip -Algorithm SHA256).Hash -ne $cableSha256) {
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
  Invoke-WebRequest -Uri $cableUrl -OutFile $cableZip -UseBasicParsing
}
$cableHash = (Get-FileHash $cableZip -Algorithm SHA256).Hash
if ($cableHash -ne $cableSha256) {
  throw "The VB-CABLE package from $cableUrl has changed (SHA-256 $cableHash). Check the new one, then update the pin in this script."
}
Expand-Archive -Path $cableZip -DestinationPath (Join-Path $cableDir "pack") -Force

npx --yes "@tauri-apps/cli@2" build --config src-tauri/installer.conf.json --bundles nsis
if ($LASTEXITCODE -ne 0) { throw "installer build failed" }

Get-ChildItem "target\release\bundle\nsis\*.exe" | Select-Object Name, Length, LastWriteTime
