# Builds the installer and copies it (plus the headless CLI) into the Hyper-V test VM.
# Run from an ADMIN Windows PowerShell:   .\scripts\deploy-vm.ps1
# Then, inside the VM, run C:\crosswire\Crosswire-setup.exe (it installs the app, the virtual
# camera and the firewall rule; it asks for administrator permission itself).
# Which VM: -VMName, else the CROSSWIRE_VM environment variable, else the only running VM.
# Compatible with Windows PowerShell 5.1.
param(
    [string]$VMName = $env:CROSSWIRE_VM,
    [string]$Destination = "C:\crosswire",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) { throw "Run this from an elevated (Administrator) PowerShell - Hyper-V file copy needs it." }

if (-not $SkipBuild) {
    & "$PSScriptRoot\build-installer.ps1"
    cargo build -p crosswire-core --example cli --release
    if ($LASTEXITCODE -ne 0) { throw "CLI build failed" }
}

$installer = Get-ChildItem "target\release\bundle\nsis\*-setup.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $installer) { throw "No installer found - run scripts\build-installer.ps1 first." }

if (-not $VMName) {
    $running = @(Get-VM | Where-Object State -eq "Running")
    if ($running.Count -ne 1) {
        throw "Say which VM to use: -VMName <name>, or set CROSSWIRE_VM. Running VMs: $((Get-VM | ForEach-Object Name) -join ', ')"
    }
    $VMName = $running[0].Name
    Write-Host "Using the running VM '$VMName'."
}
$vm = Get-VM -Name $VMName
if ($vm.State -ne "Running") { throw "VM '$VMName' is not running (state: $($vm.State))." }
Enable-VMIntegrationService -VMName $VMName -Name "Guest Service Interface"

$files = @(
    @{ Src = $installer.FullName;                Dst = "$Destination\Crosswire-setup.exe" },
    @{ Src = "target\release\examples\cli.exe";  Dst = "$Destination\cli.exe" }
)
foreach ($f in $files) {
    Write-Host "Copying $($f.Src) -> $($f.Dst)"
    # -Force overwrites an older copy. It fails if the file is in use inside the VM.
    Copy-VMFile -VMName $VMName -SourcePath (Resolve-Path $f.Src).Path -DestinationPath $f.Dst -CreateFullPath -FileSource Host -Force
}
Write-Host "Done. Inside the VM run $Destination\Crosswire-setup.exe (close the app first if it is running)."
