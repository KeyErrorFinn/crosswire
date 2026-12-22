# Builds the Windows installer (NSIS) for Crosswire, including the virtual camera, VB-Audio's VB-CABLE package and
# the firewall rule.
# Run from a normal (non-admin) PowerShell:   .\scripts\build-installer.ps1
# Output: target\release\bundle\nsis\Crosswire_<version>_x64-setup.exe
# Signed with Microsoft's Artifact Signing when CROSSWIRE_SIGN_ENDPOINT, CROSSWIRE_SIGN_ACCOUNT and CROSSWIRE_SIGN_PROFILE
# are set (see docs/SIGNING.md and scripts/sign-file.ps1); unsigned otherwise.
# Compatible with Windows PowerShell 5.1. Needs Node.js (for npx), Python 3 and internet access the first time
# (downloads the Tauri CLI, the NSIS tool and the VB-CABLE package).
$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)

# The installer bundles the virtual camera DLL.
cargo build --release -p crosswire-vcam
if ($LASTEXITCODE -ne 0) { throw "virtual camera build failed" }

$signing = [bool]($env:CROSSWIRE_SIGN_ENDPOINT -and $env:CROSSWIRE_SIGN_ACCOUNT -and $env:CROSSWIRE_SIGN_PROFILE)
$configs = @("--config", "src-tauri/installer.conf.json")
if ($signing) {
  $signScript = Join-Path $PSScriptRoot "sign-file.ps1"
  # The DLL goes into the installer as a resource: sign it before it is packed.
  & $signScript "target\release\crosswire_vcam.dll"
  # Tauri signs the app, the uninstaller and the installer with the same script.
  New-Item -ItemType Directory -Force "target\signing" | Out-Null
  $signConf = @{
    bundle = @{
      windows = @{
        signCommand = @{
          cmd  = "powershell.exe"
          args = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $signScript, "%1")
        }
      }
    }
  }
  $signConfPath = "target\signing\sign.conf.json"
  $signConf | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $signConfPath -Encoding ASCII
  $configs += @("--config", $signConfPath)
  Write-Host "Signing with Artifact Signing account $env:CROSSWIRE_SIGN_ACCOUNT."
} else {
  Write-Host "Not signing (CROSSWIRE_SIGN_* not set): the installer will be unsigned."
}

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

# The licence texts of everything built into the programs go along with them.
python scripts/third-party-licenses.py --texts target/licenses/THIRD_PARTY_LICENSES.txt
if ($LASTEXITCODE -ne 0) { throw "collecting the licence texts failed" }

npx --yes "@tauri-apps/cli@2" build @configs --bundles nsis
if ($LASTEXITCODE -ne 0) { throw "installer build failed" }

Get-ChildItem "target\release\bundle\nsis\*.exe" | Select-Object Name, Length, LastWriteTime
if ($signing) {
  Get-ChildItem "target\release\bundle\nsis\*.exe" | Get-AuthenticodeSignature | Select-Object Path, Status
}
