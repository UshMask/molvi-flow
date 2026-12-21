#Requires -Version 7.4
# Build the release setup from the same ZIP as the portable distribution.
# For a real upgrade test, pass -PreviousZip from an earlier release with
# its SHA256SUMS.txt beside it. Both test MSIs use an isolated product ID.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDir,
    [string]$Wix,
    [string]$SigningThumbprint,
    [string]$PreviousZip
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
function Assert-MolviArchiveHash([IO.FileInfo]$File) {
    $sha = (Get-FileHash -LiteralPath $File.FullName).Hash.ToLowerInvariant()
    $manifest = Join-Path $File.DirectoryName 'SHA256SUMS.txt'
    if ((Get-Content -LiteralPath $manifest) -notcontains "$sha  $($File.Name)") {
        throw "ZIP checksum mismatch: $($File.Name)"
    }
}
Assert-MolviArchiveHash $zip
$earlierVersion = '0.0.1'
if ($PreviousZip) {
    $previous = Get-Item -LiteralPath $PreviousZip
    if ($previous.PSIsContainer -or $previous.Name -cnotmatch '^MolviFlow-(\d+\.\d+\.\d+)-windows-x64\.zip$') {
        throw 'Expected a previous MolviFlow-x.y.z-windows-x64.zip.'
    }
    $earlierVersion = $Matches[1]
    if ([version]$earlierVersion -ge [version]$version) { throw 'Previous ZIP must be older than the candidate.' }
    Assert-MolviArchiveHash $previous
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
function Expand-MolviArchive([IO.FileInfo]$File, [string]$Destination) {
    $prefix = $File.BaseName + '/'
    $archive = [IO.Compression.ZipFile]::OpenRead($File.FullName)
    $hashes = @{}
    try {
        foreach ($entry in $archive.Entries) {
            $path = $entry.FullName.Replace('\','/')
            if (!$path.StartsWith($prefix, [StringComparison]::Ordinal)) { throw "Unexpected ZIP root: $path" }
            $relative = $path.Substring($prefix.Length).Replace('/','\')
            foreach ($part in $relative.Split('\')) {
                if ($part -notmatch '^[a-z0-9_][a-z0-9_.-]*$' -or $part.EndsWith('.')) { throw "Invalid package path: $relative" }
            }
            if ($hashes.ContainsKey($relative) -or $relative -eq 'Uninstall.exe') { throw "Conflicting file: $relative" }
            $to = Join-Path $Destination $relative
            [IO.Directory]::CreateDirectory((Split-Path -Parent $to)) | Out-Null
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,$to,$false)
            $hashes[$relative] = (Get-FileHash -LiteralPath $to).Hash
        }
    } finally { $archive.Dispose() }
    foreach ($required in 'molvi-desktop.exe','DirectML.dll','local-ai\llama-server.exe','START-HERE.txt','LICENSE-MIT','LICENSE-APACHE','THIRD_PARTY_NOTICES.md') {
        if (!$hashes.ContainsKey($required)) { throw "Missing $required" }
    }
    return $hashes
}
$source = Join-Path $qa $name
$expected = Expand-MolviArchive $zip $source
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
if ($PreviousZip) {
    $oldFiles = Expand-MolviArchive $previous $fixture.FullName
} else {
    $oldFiles = @{}
    foreach ($file in 'molvi-desktop.exe','START-HERE.txt') {
        $fixtureFile = Join-Path $fixture.FullName $file
        Set-Content -LiteralPath $fixtureFile 'old'
        $oldFiles[$file] = (Get-FileHash -LiteralPath $fixtureFile).Hash
    }
}
New-MolviSetup $earlier $fixture.FullName $earlierVersion $id
New-MolviSetup $testSetup $source $version $id

function Invoke-SetupTest([string]$Action, [string]$Msi, [string]$Step, [int]$ExpectedCode = 0) {
    $log = Join-Path $qa "$Step.log"
    $argsLine = "$Action `"$Msi`" /qn /norestart /l*v `"$log`""
    $process = Start-Process -FilePath "$env:SystemRoot\System32\msiexec.exe" -ArgumentList $argsLine -WindowStyle Hidden -PassThru -Wait
    if ($process.ExitCode -ne $ExpectedCode) { throw "Windows Installer returned $($process.ExitCode) at $Step. See $log" }
}
function Assert-MolviPayload([hashtable]$Files = $expected, [string]$Release = $version) {
    $registry = "HKCU:\Software\UshMask\Molvi-Test-$id\Installer"
    if ((Get-ItemPropertyValue -LiteralPath $registry -Name StartMenu) -ne $Release) { throw 'Registered version mismatch.' }
    foreach ($file in $Files.Keys) {
        if ((Get-FileHash -LiteralPath (Join-Path $installed $file)).Hash -ne $Files[$file]) { throw "Installed file mismatch: $file" }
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
    Assert-MolviPayload $oldFiles $earlierVersion
    Set-Content -LiteralPath $sentinel 'keep'
    Invoke-SetupTest '/i' $testSetup 'upgrade'
    $active = $testSetup
    Assert-MolviPayload
    if (!(Select-String -LiteralPath "$qa/upgrade.log" -Pattern 'WIX_UPGRADE_DETECTED = \{' -Quiet)) {
        throw 'Windows Installer did not detect the earlier product.'
    }
    foreach ($file in $oldFiles.Keys) {
        if (!$expected.ContainsKey($file) -and (Test-Path -LiteralPath (Join-Path $installed $file) -PathType Leaf)) {
            throw "Obsolete file left behind after upgrade: $file"
        }
    }
    if ((Get-Content -LiteralPath $sentinel) -ne 'keep') { throw 'Personal file missing after upgrade.' }
    Invoke-SetupTest '/i' $earlier 'reject-downgrade' 1603
    if (!(Select-String -LiteralPath "$qa/reject-downgrade.log" -Pattern 'WIX_DOWNGRADE_DETECTED = \{' -Quiet)) {
        throw 'Installation failed without detecting the newer product.'
    }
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
if ($PreviousZip) { Write-Host "Verified release payloads: $earlierVersion ($($oldFiles.Count) files) -> $version ($($expected.Count) files)." }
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
