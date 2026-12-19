# Installs (or updates) the Crosswire virtual camera on THIS PC. Run from an ADMIN Windows PowerShell,
# e.g. inside the VM:   C:\crosswire\install-vcam.ps1
# Compatible with Windows PowerShell 5.1.
#
# What it does:
#   * copies crosswire_vcam.dll (next to this script, or -Source) to %ProgramFiles%\Crosswire
#   * registers it as a COM class under HKLM (Windows' Frame Server loads it as a camera source)
#   * creates %ProgramData%\KeyErrorFinn\Crosswire for the DLL's log file (vcam.log)
# The camera itself only appears while the Crosswire app is receiving a webcam stream.
param(
    [string]$Source = (Join-Path $PSScriptRoot "crosswire_vcam.dll")
)

$ErrorActionPreference = "Stop"
$clsid = "{5B7C2E6A-3F1D-4C8B-9A52-6D0E1F4B7A31}"
$destDir = Join-Path $env:ProgramFiles "Crosswire"
$dest = Join-Path $destDir "crosswire_vcam.dll"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw "Run this from an elevated (Administrator) PowerShell." }
if (-not (Test-Path $Source)) { throw "crosswire_vcam.dll not found at $Source" }
if ([Environment]::OSVersion.Version.Build -lt 22000) { Write-Warning "Virtual cameras need Windows 11 (build 22000+); this is build $([Environment]::OSVersion.Version.Build)." }

# The Frame Server keeps the DLL loaded while any app uses a camera: stop it so the file can be replaced.
Write-Host "Stopping Windows Camera Frame Server..."
Stop-Service -Name FrameServer -Force -ErrorAction SilentlyContinue

New-Item -ItemType Directory -Force -Path $destDir | Out-Null
Copy-Item -Force -Path $Source -Destination $dest
Write-Host "Installed $dest"

# COM registration (reg.exe writes the unnamed default value reliably in Windows PowerShell 5.1).
$key = "HKLM\SOFTWARE\Classes\CLSID\$clsid"
reg add "$key" /ve /d "Crosswire Virtual Camera" /f | Out-Null
reg add "$key\InprocServer32" /ve /d "$dest" /f | Out-Null
reg add "$key\InprocServer32" /v ThreadingModel /d Both /f | Out-Null
Write-Host "Registered $clsid"

# Log folder: the Frame Server runs as LocalService (S-1-5-19).
$logDir = Join-Path $env:ProgramData "KeyErrorFinn\Crosswire"
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
icacls $logDir /grant "*S-1-5-19:(OI)(CI)M" "*S-1-5-32-545:(OI)(CI)RX" | Out-Null
# LocalService must be able to read the DLL.
icacls $destDir /grant "*S-1-5-19:(OI)(CI)RX" | Out-Null

Start-Service -Name FrameServer -ErrorAction SilentlyContinue
Write-Host "Done. Start the Crosswire app and receive a webcam stream; then pick 'Crosswire Camera' in Teams/Zoom/Chrome."
Write-Host "Log file (for troubleshooting): $logDir\vcam.log"
