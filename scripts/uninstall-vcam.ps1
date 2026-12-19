# Removes the Crosswire virtual camera registration. Run from an ADMIN Windows PowerShell.
$ErrorActionPreference = "Stop"
$clsid = "{5B7C2E6A-3F1D-4C8B-9A52-6D0E1F4B7A31}"
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw "Run this from an elevated (Administrator) PowerShell." }
Stop-Service -Name FrameServer -Force -ErrorAction SilentlyContinue
reg delete "HKLM\SOFTWARE\Classes\CLSID\$clsid" /f 2>$null | Out-Null
$destDir = Join-Path $env:ProgramFiles "Crosswire"
if (Test-Path $destDir) { Remove-Item -Recurse -Force $destDir }
Start-Service -Name FrameServer -ErrorAction SilentlyContinue
Write-Host "Virtual camera removed."
