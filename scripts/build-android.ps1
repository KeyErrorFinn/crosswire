<#
  Builds the Android phone app (debug APK, installable by sideloading).

  Output: android\app\build\outputs\apk\debug\app-debug.apk
  Install on a phone with USB debugging:   adb install -r <that file>

  -Play builds the signed bundle for Google Play instead (docs/workflows/play-store.md):
  androidppuild\outputsundle
eleasepp-release.aab

  Needs the Android SDK (Android Studio installs it) and a JDK 17-21. The page the app shows lives in
  the phone-web folder and is bundled automatically.
#>
param([switch]$Play)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$android = Join-Path $root 'android'
if ($Play -and -not $env:CROSSWIRE_KEYSTORE) { throw 'Google Play only takes a signed bundle. Set the CROSSWIRE_KEYSTORE variables first (docs/workflows/play-store.md).' }

# A JDK Gradle 8.14 can run on: JAVA_HOME if it is 17-21, else look in the usual places.
function Test-Jdk($dir) {
  if (-not $dir -or -not (Test-Path (Join-Path $dir 'bin\java.exe'))) { return $false }
  $v = (& (Join-Path $dir 'bin\java.exe') -version 2>&1 | Select-Object -First 1) -join ''
  return $v -match '"(17|18|19|20|21)\.'
}
$candidates = @($env:JAVA_HOME, 'C:\Program Files\Java\jdk-17', 'D:\Program Files\Java\jdk-17',
  'C:\Program Files\Eclipse Adoptium\jdk-17*', 'C:\Program Files\Microsoft\jdk-17*', 'C:\Program Files\Android\Android Studio\jbr') | Where-Object { $_ }
$jdk = $null
foreach ($c in $candidates) {
  foreach ($d in (Resolve-Path $c -ErrorAction SilentlyContinue)) { if (Test-Jdk $d.Path) { $jdk = $d.Path; break } }
  if ($jdk) { break }
}
if (-not $jdk) { throw 'No JDK 17-21 found. Install one (or set JAVA_HOME) and run again.' }
$env:JAVA_HOME = $jdk

# Tell Gradle where the SDK is (not committed).
$props = Join-Path $android 'local.properties'
if (-not (Test-Path $props)) {
  $sdk = $env:ANDROID_HOME
  if (-not $sdk) { $sdk = Join-Path $env:LOCALAPPDATA 'Android\Sdk' }
  if (-not (Test-Path $sdk)) { throw "Android SDK not found at $sdk. Install Android Studio or set ANDROID_HOME." }
  Set-Content $props ('sdk.dir=' + ($sdk -replace '\\', '/'))
}

Push-Location $android
try {
  & .\gradlew.bat $(if ($Play) { ':app:bundleRelease' } else { ':app:assembleDebug' }) --no-daemon
  if ($LASTEXITCODE -ne 0) { throw 'Gradle build failed' }
} finally { Pop-Location }
if ($Play) { Write-Host "`nBundle: $android\app\build\outputs\bundle\release\app-release.aab" }
else { Write-Host "`nAPK: $android\app\build\outputs\apk\debug\app-debug.apk" }
