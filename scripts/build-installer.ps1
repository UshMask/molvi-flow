#Requires -Version 7.4
# Build the release setup from the same ZIP as the portable distribution.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$Wix,
    [string]$SigningThumbprint
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($SigningThumbprint) {
    & "$PSScriptRoot/authenticode.ps1" -Check -Thumbprint $SigningThumbprint | Out-Null
}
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
if (!$Wix) {
    $tools = Join-Path $qa 'tools'
    & dotnet tool install wix --version 5.0.2 --tool-path $tools --source https://api.nuget.org/v3/index.json
    if ($LASTEXITCODE) { throw 'WiX download failed.' }
    $Wix = Join-Path $tools 'wix.exe'
}
$Wix = (Resolve-Path -LiteralPath $Wix).Path
# Only explicit, literal package paths enter the MSI file and removal tables.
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
function New-MolviSetup([string]$OutputPath, [string]$Tree, [string]$Release, [string]$TestId) {
    $spec = "$OutputPath.wxs"
    $options = @()
    if ($TestId) { $options += @('--test-id', $TestId) }
    & python "$PSScriptRoot/installer/windows_msi.py" $Tree $Release $spec @options
    if ($LASTEXITCODE) { throw 'MSI generation failed.' }
    & $Wix build -arch x64 -pdbtype none -intermediateFolder "$OutputPath.obj" $spec -o $OutputPath
    if ($LASTEXITCODE -or !(Test-Path -LiteralPath $OutputPath -PathType Leaf)) { throw 'WiX compilation failed.' }
}

# Use real per-user Windows Installer paths. A unique product family, shortcut,
# registry and folder prevent collisions with the installed application.
$id = [guid]::NewGuid().ToString('N').Substring(0,12)
$installed = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) "Programs\Molvi-Test-$id"
$link = Join-Path ([Environment]::GetFolderPath('Programs')) "Molvi Test $id.lnk"
if ((Test-Path -LiteralPath $installed) -or (Test-Path -LiteralPath $link)) { throw 'Unexpected test location.' }
$testSetup = Join-Path $qa 'test.msi'
$earlier = Join-Path $qa 'earlier.msi'
$fixture = New-Item -ItemType Directory -Path "$qa/earlier"
foreach ($file in 'molvi-desktop.exe','START-HERE.txt') {
    Set-Content -LiteralPath (Join-Path $fixture.FullName $file) 'old'
}
New-MolviSetup $earlier $fixture.FullName '0.0.1' $id
New-MolviSetup $testSetup $source $version $id

function Invoke-SetupTest([string]$Action, [string]$Msi, [string]$Step, [int]$ExpectedCode = 0) {
    $log = Join-Path $qa "$Step.log"
    $argsLine = "$Action `"$Msi`" /qn /norestart /l*v `"$log`""
    $process = Start-Process -FilePath "$env:SystemRoot\System32\msiexec.exe" -ArgumentList $argsLine -WindowStyle Hidden -PassThru -Wait
    if ($process.ExitCode -ne $ExpectedCode) { throw "Windows Installer returned $($process.ExitCode) at $Step. See $log" }
}
function Assert-MolviPayload {
    foreach ($file in $expected.Keys) {
        if ((Get-FileHash -LiteralPath (Join-Path $installed $file)).Hash -ne $expected[$file]) { throw "Installed file mismatch: $file" }
    }
    $target = (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath
    if ($target -ne (Join-Path $installed 'molvi-desktop.exe')) { throw 'Start menu shortcut mismatch.' }
}

$sentinel = Join-Path $installed 'personal.txt'
$active = $null
try {
    Invoke-SetupTest '/i' $testSetup 'fresh'
    $active = $testSetup
    Assert-MolviPayload
    Invoke-SetupTest '/x' $testSetup 'remove-fresh'
    $active = $null
    if ((Test-Path -LiteralPath $installed) -or (Test-Path -LiteralPath $link)) { throw 'Incomplete removal.' }

    Invoke-SetupTest '/i' $earlier 'initial'
    $active = $earlier
    Set-Content -LiteralPath $sentinel 'keep'
    Invoke-SetupTest '/i' $testSetup 'upgrade'
    $active = $testSetup
    Assert-MolviPayload
    Invoke-SetupTest '/i' $earlier 'reject-downgrade' 1603
    Assert-MolviPayload
    Invoke-SetupTest '/x' $testSetup 'uninstall'
    $active = $null
    if ((Test-Path -LiteralPath $link) -or (Get-Content -LiteralPath $sentinel) -ne 'keep' -or
        @(Get-ChildItem -LiteralPath $installed -Recurse -Force).Count -ne 1) { throw 'Unsafe uninstall.' }

    # Legacy portable builds have no MSI product record.
    Set-Content -LiteralPath (Join-Path $installed 'molvi-desktop.exe') 'portable'
    Invoke-SetupTest '/i' $testSetup 'adopt-portable'
    $active = $testSetup
    Assert-MolviPayload
} finally {
    if ($active) { Invoke-SetupTest '/x' $active 'cleanup' }
}
if ((Get-Content -LiteralPath $sentinel) -ne 'keep') { throw 'Personal file missing.' }
Remove-Item -LiteralPath $sentinel
[IO.Directory]::Delete($installed, $false)
Write-Host "Verified MSI upgrade, downgrade refusal, portable migration and removal for $($expected.Count) files."
$setupName = "$name-setup.msi"
$output = Join-Path $qa $setupName
if ($SigningThumbprint) {
    $payload = Get-AuthenticodeSignature -LiteralPath (Join-Path $source 'molvi-desktop.exe')
    if ($payload.Status -ne 'Valid' -or $payload.SignerCertificate.Thumbprint -ne $SigningThumbprint) {
        throw 'Sign the packaged application with the same certificate first.'
    }
}
New-MolviSetup $output $source $version $null
if ($SigningThumbprint) { & "$PSScriptRoot/authenticode.ps1" -File $output -Thumbprint $SigningThumbprint }
# Inspect the actual distributable, not just the temporary test product.
$inspect = Join-Path $qa 'inspect'
$review = Join-Path $qa 'review.wxs'
& $Wix msi decompile $output -x $inspect -o $review
if ($LASTEXITCODE) { throw 'Cannot inspect final MSI.' }
[xml]$spec = Get-Content -Raw -LiteralPath $review
$product = $spec.Wix.Package
if ($product.Name -ne 'Molvi Flow' -or $product.Scope -ne 'perUser' -or $product.Version -ne $version -or
    $product.SelectSingleNode(".//*[@Id='AppDir']").Name -ne 'Molviflow' -or
    $product.SelectNodes(".//*[local-name()='CustomAction']").Count -ne 0) { throw 'Unexpected MSI identity or actions.' }
$payloadDir = Join-Path $inspect 'File'
if (@(Get-ChildItem -LiteralPath $payloadDir -File).Count -ne $expected.Count) { throw 'Wrong MSI payload count.' }
foreach ($file in $expected.Keys) {
    $relative = $file.Replace('\','/').ToLowerInvariant()
    $digest = [Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($relative))
    $key = 'F' + [Convert]::ToHexString($digest).Substring(0,24).ToLowerInvariant()
    if ((Get-FileHash -LiteralPath (Join-Path $payloadDir $key)).Hash -ne $expected[$file]) {
        throw "MSI payload mismatch: $file"
    }
}
$hash = (Get-FileHash -LiteralPath $output).Hash.ToLowerInvariant()
$dest = Join-Path $package $setupName
Copy-Item -LiteralPath $output -Destination $dest
if ((Get-FileHash -LiteralPath $dest).Hash -ne $hash) { throw 'Setup copy failed.' }
$lines = @(Get-Content -LiteralPath $checksums | Where-Object { !$_.EndsWith("  $setupName") })
($lines + "$hash  $setupName") | Set-Content -LiteralPath $checksums -Encoding ascii
"$hash  $setupName" | Set-Content -LiteralPath "$dest.sha256" -Encoding ascii
Write-Host "Setup: $dest"
Write-Host "Setup SHA256: $hash"
