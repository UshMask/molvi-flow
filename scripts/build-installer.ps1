#Requires -Version 7.4
# Build the release setup from the same ZIP as the portable distribution.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$MakeNSIS,
    [string]$SigningThumbprint
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$package = (Resolve-Path -LiteralPath $PackageDir).Path
$zips = @(Get-ChildItem -LiteralPath $package -File -Filter 'MolviFlow-*-windows-x64.zip')
if ($zips.Count -ne 1 -or $zips[0].Name -cnotmatch '^MolviFlow-(\d+\.\d+\.\d+)-windows-x64\.zip$') {
    throw 'Expected one MolviFlow-x.y.z-windows-x64.zip.'
}
$version = $Matches[1]
$zip = $zips[0]
$name = $zip.BaseName
$checksums = Join-Path $package 'SHA256SUMS.txt'
$zipHash = (Get-FileHash -LiteralPath $zip.FullName).Hash.ToLowerInvariant()
if ((Get-Content -LiteralPath $checksums) -notcontains "$zipHash  $($zip.Name)") {
    throw 'ZIP checksum mismatch.'
}
$qaBase = Join-Path $root 'target/qa'
$work = if ($package.StartsWith("$qaBase\", [StringComparison]::OrdinalIgnoreCase)) {
    Split-Path -Parent $package
} else {
    Join-Path $qaBase (Get-Date -Format 'yyyy-MM-dd')
}
$qa = Join-Path $work "setup-$([guid]::NewGuid().ToString('N').Substring(0,10))"
New-Item -ItemType Directory -Path $qa | Out-Null
if (!$MakeNSIS) {
    $compiler = Join-Path $qa 'nsis.zip'
    Invoke-WebRequest 'https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.13/nsis-3.13.zip' -OutFile $compiler
    if ((Get-FileHash -LiteralPath $compiler).Hash -ne 'ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8') {
        throw 'NSIS archive checksum mismatch.'
    }
    Expand-Archive -LiteralPath $compiler -DestinationPath $qa
    $MakeNSIS = Join-Path $qa 'nsis-3.13/makensis.exe'
}
$MakeNSIS = (Resolve-Path -LiteralPath $MakeNSIS).Path

# Only let literal package member names enter the generated NSIS macro.
$source = Join-Path $qa $name
$archive = [IO.Compression.ZipFile]::OpenRead($zip.FullName)
$expected = @{}
try {
    foreach ($entry in $archive.Entries) {
        $path = $entry.FullName.Replace('\','/')
        if (!$path.StartsWith("$name/", [StringComparison]::Ordinal)) { throw "Unexpected ZIP root: $path" }
        $relative = $path.Substring($name.Length+1).Replace('/','\')
        foreach ($part in $relative.Split('\')) {
            if ($part -notmatch '^[a-z0-9_][a-z0-9_.-]*$' -or $part.EndsWith('.')) { throw "Invalid package path: $relative" }
        }
        if ($expected.ContainsKey($relative) -or $relative -eq 'Uninstall.exe') { throw "Conflicting file: $relative" }
        $to = Join-Path $source $relative
        [IO.Directory]::CreateDirectory((Split-Path -Parent $to)) | Out-Null
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,$to,$false)
        $expected[$relative] = (Get-FileHash -LiteralPath $to).Hash
    }
} finally { $archive.Dispose() }
foreach ($required in 'molvi-desktop.exe','DirectML.dll','local-ai\llama-server.exe','START-HERE.txt','LICENSE-MIT','LICENSE-APACHE','THIRD_PARTY_NOTICES.md') {
    if (!$expected.ContainsKey($required)) { throw "Missing $required" }
}
$size = [Math]::Ceiling((Get-ChildItem -LiteralPath $source -File -Recurse | Measure-Object Length -Sum).Sum / 1KB)
$manifest = Join-Path $qa 'manifest.nsh'
$dirs = Get-ChildItem -LiteralPath $source -Directory -Recurse | Sort-Object FullName -Descending
@(
    '!macro EachDirectory OP'
    foreach ($dir in $dirs) {
        '  !insertmacro ${OP} "' + [IO.Path]::GetRelativePath($source,$dir.FullName) + '"'
    }
    '!macroend'
    '!macro EachFile OP'
    foreach ($file in ($expected.Keys | Sort-Object)) {
        '  !insertmacro ${OP} "' + $file + '"'
    }
    '  !insertmacro ${OP} "Uninstall.exe"'
    '!macroend'
) | Set-Content -LiteralPath $manifest -Encoding utf8BOM

function New-MolviSetup([string]$OutputPath, [switch]$Isolated) {
    $compileArgs = @(
        '/V2', '/WX', '/INPUTCHARSET','UTF8', "/DVERSION=$version", "/DSIZE_KB=$size",
        "/DMANIFEST=$manifest", "/DSOURCE=$source", "/DOUTPUT=$OutputPath",
        "/DAPP_ICON=$root\crates\molvi-desktop\assets\molvi-flow.ico"
    )
    if ($Isolated) { $compileArgs += "/DQA_ROOT=$qa" }
    $oldTemp, $oldTmp = $env:TEMP, $env:TMP
    try {
        $env:TEMP = $qa
        $env:TMP = $qa
        & $MakeNSIS @compileArgs "$PSScriptRoot\installer\windows.nsi"
    } finally {
        $env:TEMP = $oldTemp
        $env:TMP = $oldTmp
    }
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $OutputPath -PathType Leaf)) { throw 'NSIS compilation failed.' }
}

# The smoke binary has a fixed disposable path and no registry or shortcut code.
function Invoke-MolviSetupTest([string]$Program, [int]$ExpectedCode = 0, [string]$Arguments = '/S') {
    $process = Start-Process -FilePath $Program -ArgumentList $Arguments -WorkingDirectory $qa -WindowStyle Hidden -PassThru -Environment @{
        TEMP = $qa
        TMP = $qa
        APPDATA = $qa
        LOCALAPPDATA = $qa
    }
    if (!$process.WaitForExit(90000)) { throw 'Isolated installer timed out.' }
    if ($process.ExitCode -ne $ExpectedCode) { throw "Setup returned $($process.ExitCode), expected $ExpectedCode" }
}
$testSetup = Join-Path $qa 'isolated.exe'
$installed = Join-Path $qa 'installed'
New-MolviSetup $testSetup -Isolated
Invoke-MolviSetupTest $testSetup
function Assert-MolviPayload {
    foreach ($file in $expected.Keys) {
        if ((Get-FileHash -LiteralPath (Join-Path $installed $file)).Hash -ne $expected[$file]) { throw "Installed file mismatch: $file" }
    }
}
Assert-MolviPayload
$sentinel = Join-Path $installed 'personal.txt'
Set-Content -LiteralPath $sentinel 'keep'
$marker = Join-Path $installed 'START-HERE.txt'
Set-Content -LiteralPath $marker 'old'
foreach ($file in 'molvi-desktop.exe','local-ai\llama-server.exe') {
    $handle = [IO.File]::Open((Join-Path $installed $file), 'Open', 'Read', 'None')
    try { Invoke-MolviSetupTest $testSetup 32 } finally { $handle.Dispose() }
    if ((Get-Content -LiteralPath $marker) -ne 'old') { throw 'Update wrote files before checking locks.' }
}
Invoke-MolviSetupTest $testSetup
Assert-MolviPayload
# Run a copy synchronously, with _?= last and unquoted as required by NSIS.
$remove = Join-Path $qa 'remove-test.exe'
Copy-Item -LiteralPath (Join-Path $installed 'Uninstall.exe') -Destination $remove
Invoke-MolviSetupTest $remove 0 "/S _?=$installed"
$remaining = @(Get-ChildItem -LiteralPath $installed -Recurse -Force)
if ($remaining.Count -ne 1 -or $remaining[0].FullName -ne $sentinel -or (Get-Content -LiteralPath $sentinel) -ne 'keep') {
    throw 'Uninstall left unexpected files or removed unrelated content.'
}
Write-Host "Verified isolated install, busy-file refusal, upgrade and removal for $($expected.Count) package files."

$setupName = "$name-setup.exe"
$output = Join-Path $qa $setupName
if ($SigningThumbprint) {
    $payload = Get-AuthenticodeSignature -LiteralPath (Join-Path $source 'molvi-desktop.exe')
    if ($payload.Status -ne 'Valid' -or $payload.SignerCertificate.Thumbprint -ne $SigningThumbprint) {
        throw 'Sign the packaged application with the same certificate first.'
    }
}
New-MolviSetup $output
if ($SigningThumbprint) { & "$PSScriptRoot/authenticode.ps1" -File $output -Thumbprint $SigningThumbprint }
$hash = (Get-FileHash -LiteralPath $output).Hash.ToLowerInvariant()
$dest = Join-Path $package $setupName
Copy-Item -LiteralPath $output -Destination $dest
if ((Get-FileHash -LiteralPath $dest).Hash -ne $hash) { throw 'Setup copy failed.' }
$lines = @(Get-Content -LiteralPath $checksums | Where-Object { !$_.EndsWith("  $setupName") })
($lines + "$hash  $setupName") | Set-Content -LiteralPath $checksums -Encoding ascii
Write-Host "Setup: $dest"
Write-Host "Setup SHA256: $hash"
