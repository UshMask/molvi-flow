# Isolated Android toolchain: no administrator rights or global PATH changes.
[CmdletBinding()]
param([switch]$AcceptAndroidLicenses, [switch]$ToolsOnly, [string]$PythonExecutable = 'python')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$tools = Join-Path $root 'target\android-tools'
New-Item -ItemType Directory -Force $tools | Out-Null
$env:GRADLE_USER_HOME = Join-Path $tools 'gradle-home'
$env:ANDROID_HOME = Join-Path $tools 'sdk'
$env:ANDROID_SDK_ROOT = $env:ANDROID_HOME
if (-not $env:JAVA_HOME) {
    $java = Get-Command java.exe -ErrorAction SilentlyContinue
    if ($java) { $env:JAVA_HOME = Split-Path (Split-Path $java.Source -Parent) -Parent }
}
if (-not $env:JAVA_HOME -or -not (Test-Path "$env:JAVA_HOME\bin\java.exe")) {
    throw 'JDK 17 or 21 is required. Set JAVA_HOME to its installation directory.'
}
& $PythonExecutable (Join-Path $PSScriptRoot 'fetch-android-tools.py')
if ($LASTEXITCODE) { throw 'Android tool download/verification failed.' }
if ($ToolsOnly) { Write-Output "Tools ready: $tools"; return }
$sdkmanager = "$env:ANDROID_HOME\cmdline-tools\latest\bin\sdkmanager.bat"
if ($AcceptAndroidLicenses) {
    # Only use this switch after the user has accepted Google's Android SDK terms.
    1..100 | ForEach-Object { 'y' } | & $sdkmanager "--sdk_root=$env:ANDROID_HOME" --licenses
    if ($LASTEXITCODE) { throw 'Android SDK license acceptance failed.' }
}
& $sdkmanager "--sdk_root=$env:ANDROID_HOME" 'platform-tools' 'platforms;android-35' 'build-tools;35.0.0'
if ($LASTEXITCODE) {
    if (-not $AcceptAndroidLicenses) { throw 'Android SDK installation failed. Review/accept licenses using sdkmanager --licenses.' }
    Write-Warning 'sdkmanager could not install packages. Trying verified official SDK archives with the accepted license terms.'
    & $PythonExecutable (Join-Path $PSScriptRoot 'fetch-android-tools.py') --accept-android-licenses
    if ($LASTEXITCODE) { throw 'Verified Android SDK archive installation failed.' }
}
Write-Output "Android SDK ready: $env:ANDROID_HOME"
