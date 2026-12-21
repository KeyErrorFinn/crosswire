# Signs one file with Microsoft's Artifact Signing (formerly Azure Trusted Signing), via SignTool and Microsoft's
# Artifact Signing client ("dlib"). build-installer.ps1 calls it for the virtual camera DLL and hands it to Tauri as
# the sign command (Tauri then calls it for the app, the uninstaller and the installer).
#
#   .\scripts\sign-file.ps1 <file>
#
# It needs, as environment variables (nothing is stored in the repository):
#   CROSSWIRE_SIGN_ENDPOINT   the account's regional endpoint, e.g. https://weu.codesigning.azure.net
#   CROSSWIRE_SIGN_ACCOUNT    the Artifact Signing account name
#   CROSSWIRE_SIGN_PROFILE    the certificate profile name
#   AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET
#                             an app registration allowed to sign with that profile (read by the client's Azure sign-in;
#                             without them it falls back to an Azure CLI / PowerShell sign-in on this PC)
# Optional:
#   CROSSWIRE_SIGNTOOL        path to signtool.exe (default: the newest x64 one in the Windows 10/11 SDK)
#   CROSSWIRE_SIGN_DLIB       path to Azure.CodeSigning.Dlib.dll (default: searched where Microsoft's
#                             "Artifact Signing Client Tools" installer and the NuGet package put it)
#
# Files that already carry a valid signature (VB-Audio's VB-CABLE setup, for example) are left alone: they must stay
# exactly as their makers ship them.
# Compatible with Windows PowerShell 5.1.
param([Parameter(Mandatory = $true)][string]$File)
$ErrorActionPreference = "Stop"

$endpoint = $env:CROSSWIRE_SIGN_ENDPOINT
$account = $env:CROSSWIRE_SIGN_ACCOUNT
$profileName = $env:CROSSWIRE_SIGN_PROFILE
if (-not $endpoint -or -not $account -or -not $profileName) {
  throw "Signing is not set up: set CROSSWIRE_SIGN_ENDPOINT, CROSSWIRE_SIGN_ACCOUNT and CROSSWIRE_SIGN_PROFILE (see docs/SIGNING.md)."
}
if (-not (Test-Path -LiteralPath $File)) { throw "No such file: $File" }
$File = (Resolve-Path -LiteralPath $File).Path

$existing = Get-AuthenticodeSignature -LiteralPath $File
if ($existing.Status -eq "Valid") {
  Write-Host "Already signed by $($existing.SignerCertificate.Subject), left as it is: $File"
  exit 0
}

# SignTool: Microsoft asks for 10.0.2261.755 or newer; the 20348 SDK's does not work with the dlib.
$signtool = $env:CROSSWIRE_SIGNTOOL
if (-not $signtool) {
  $kits = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
  $signtool = Get-ChildItem -Path $kits -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
    Where-Object { $_.Directory.Name -eq "x64" -and $_.FullName -notmatch "\\10\.0\.20348\." } |
    Sort-Object { $_.VersionInfo.FileVersionRaw } -Descending |
    Select-Object -First 1 -ExpandProperty FullName
}
if (-not $signtool -or -not (Test-Path -LiteralPath $signtool)) {
  throw "signtool.exe not found: install the Windows SDK, or set CROSSWIRE_SIGNTOOL."
}

# The x64 dlib, to match the x64 SignTool.
$dlib = $env:CROSSWIRE_SIGN_DLIB
if (-not $dlib) {
  $roots = @($env:LOCALAPPDATA, $env:ProgramFiles, ${env:ProgramFiles(x86)}, (Join-Path $PSScriptRoot "..\target\signing")) |
    Where-Object { $_ -and (Test-Path -LiteralPath $_) }
  foreach ($root in $roots) {
    $dlib = Get-ChildItem -Path $root -Filter Azure.CodeSigning.Dlib.dll -Recurse -ErrorAction SilentlyContinue |
      Where-Object { $_.FullName -notmatch "\\x86\\" } |
      Select-Object -First 1 -ExpandProperty FullName
    if ($dlib) { break }
  }
}
if (-not $dlib -or -not (Test-Path -LiteralPath $dlib)) {
  throw "Azure.CodeSigning.Dlib.dll not found: install Microsoft's Artifact Signing Client Tools (winget install -e --id Microsoft.Azure.ArtifactSigningClientTools), or set CROSSWIRE_SIGN_DLIB."
}

# The client reads the account from a small JSON file (Microsoft's documented format).
$work = Join-Path $PSScriptRoot "..\target\signing"
New-Item -ItemType Directory -Force $work | Out-Null
$metadata = Join-Path $work "metadata.json"
$meta = [ordered]@{
  Endpoint               = $endpoint
  CodeSigningAccountName = $account
  CertificateProfileName = $profileName
  CorrelationId          = "crosswire-build"
}
# With an app registration in the environment, use only that (no surprise browser sign-in in the middle of a build).
if ($env:AZURE_CLIENT_ID -and $env:AZURE_CLIENT_SECRET -and $env:AZURE_TENANT_ID) {
  $meta.ExcludeCredentials = @(
    "ManagedIdentityCredential", "WorkloadIdentityCredential", "SharedTokenCacheCredential", "VisualStudioCredential",
    "VisualStudioCodeCredential", "AzureCliCredential", "AzurePowerShellCredential", "AzureDeveloperCliCredential",
    "InteractiveBrowserCredential"
  )
}
$meta | ConvertTo-Json | Set-Content -LiteralPath $metadata -Encoding ASCII

# Timestamped: the service's certificates are valid for three days only, the timestamp keeps the signature valid after.
& $signtool sign /v /fd SHA256 /tr "http://timestamp.acs.microsoft.com" /td SHA256 /dlib $dlib /dmdf $metadata $File
if ($LASTEXITCODE -ne 0) { throw "signing failed for $File (signtool exit code $LASTEXITCODE)" }
