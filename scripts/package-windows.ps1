# Build and validate a local Windows x64 ZIP. Does not publish or install.
# Run with PowerShell 7.4+ from a Windows x64 Rust environment.
#Requires -Version 7.4
param([string]$LlamaArchive, [string]$SigningThumbprint)
$ErrorActionPreference = 'Stop'
if ($SigningThumbprint) {
    & "$PSScriptRoot/authenticode.ps1" -Check -Thumbprint $SigningThumbprint | Out-Null
}
$root = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $root
try {
    $metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'Unable to read Cargo metadata.' }
    $version = ($metadata.packages | Where-Object name -eq 'molvi-desktop').version
    if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Invalid desktop version.' }
    $name = "MolviFlow-$version-windows-x64"
    $stamp = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
    $qa = Join-Path $root "target/qa/$([DateTime]::Now.ToString('yyyy-MM-dd'))/package-$stamp"
    $output = Join-Path $root "dist/$name-$stamp"
    $stage = Join-Path $qa $name
    $check = Join-Path $qa 'Распакованный пакет'
    if ((Test-Path -LiteralPath $qa) -or (Test-Path -LiteralPath $output)) { throw 'Use a fresh output directory.' }

    & "$PSScriptRoot/build-release.ps1" -Public
    $release = Join-Path $metadata.target_directory 'release'
    $exe = Join-Path $release 'molvi-desktop.exe'
    $dll = Join-Path $release 'DirectML.dll'
    $dllHash = '9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1'
    if ((Get-FileHash -LiteralPath $dll).Hash -ne $dllHash) {
        throw 'Review the DirectML binary and matching redistribution notices.'
    }
    $binary = [IO.File]::ReadAllBytes($exe)
    $pe = [BitConverter]::ToInt32($binary, 60)
    if ([BitConverter]::ToUInt32($binary, $pe) -ne 0x4550 -or
        [BitConverter]::ToUInt16($binary, $pe + 4) -ne 0x8664) { throw 'Expected an x64 PE.' }
    $binary = $null
    New-Item -ItemType Directory -Path $stage | Out-Null
    Copy-Item -LiteralPath $exe, $dll -Destination $stage
    $stagedExe = Join-Path $stage 'molvi-desktop.exe'
    if ($SigningThumbprint) { & "$PSScriptRoot/authenticode.ps1" -File $stagedExe -Thumbprint $SigningThumbprint }
    $expected = (Get-FileHash -LiteralPath $stagedExe).Hash
    $entries = @(
        'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD_PARTY_NOTICES.md', 'PRIVACY.md', 'SECURITY.md',
        'docs/MODELS.md', 'docs/architecture/DEPENDENCY_LICENSES.md',
        'docs/quickstart.md', 'docs/troubleshooting.md', 'docs/WAKE-WORD-MODELS.md',
        'docs/architecture/SIGNED-UPDATES.md', 'android/PC_EXCHANGE.md',
        'docs/media/quick-mic.png', 'docs/media/quick-success.png', 'docs/media/examples.png', 'docs/media/speech-sample.png',
        'docs/media/quick-edit.png', 'docs/media/dictionary-check.png',
        'docs/media/preferences.png', 'docs/media/appearance-dark.png',
        'docs/media/correction.png', 'docs/media/words.png',
        'licenses/Tabler-Icons-MIT.txt', 'licenses/nnnoiseless/COPYING',
        'licenses/kenlm-rs/LICENSE', 'licenses/kenlm-rs/COPYING',
        'licenses/kenlm-rs/COPYING.3', 'licenses/kenlm-rs/COPYING.LESSER.3',
        'licenses/FluentSystemIcons/LICENSE',
        'licenses/GigaAM-v3/GigaAM-LICENSE.txt',
        'licenses/GigaAM-v3/MODEL.txt',
        'licenses/Microsoft.AI.DirectML-1.15.4/LICENSE-CODE.txt',
        'licenses/Microsoft.AI.DirectML-1.15.4/LICENSE.txt',
        'licenses/Microsoft.AI.DirectML-1.15.4/ThirdPartyNotices.txt',
        'licenses/Slint-Royalty-free-2.0.md',
        'licenses/Voica/LICENSE',
        'licenses/taffy-0.10.1/LICENSE.md',
        'licenses/rspolib-0.1.2/LICENSE',
        'licenses/llama.cpp-b13171/LICENSE-LLVM-OpenMP',
        'licenses/llama.cpp-b13171/LICENSE-llama.cpp',
        'licenses/onnxruntime/1.21.0/LICENSE',
        'licenses/onnxruntime/1.21.0/ThirdPartyNotices.txt',
        'licenses/onnxruntime/1.31.0/LICENSE',
        'licenses/onnxruntime/1.31.0/ThirdPartyNotices.txt',
        'licenses/ort-2.0.0-rc.15/LICENSE-MIT'
    )
    foreach ($entry in $entries) {
        $to = Join-Path $stage $entry
        [IO.Directory]::CreateDirectory((Split-Path -Parent $to)) | Out-Null
        Copy-Item -LiteralPath (Join-Path $root $entry) -Destination $to
    }
    Copy-Item -LiteralPath 'docs/windows-start.txt' -Destination (Join-Path $stage 'START-HERE.txt')
    $appendix = Join-Path $stage 'licenses/CARGO-WINDOWS.txt'
    python scripts/windows_notices.py --output $appendix
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $appendix -PathType Leaf)) {
        throw 'Missing or incomplete Cargo license appendix.'
    }
    & "$PSScriptRoot/prepare-local-ai.ps1" -AppDir $stage -ArchivePath $LlamaArchive -LicensePath (Join-Path $root 'licenses/llama.cpp-b13171/LICENSE-llama.cpp')
    $engineFiles = Get-ChildItem -LiteralPath (Join-Path $stage 'local-ai') -File
    $files = Get-ChildItem -LiteralPath $stage -Recurse -File
    if ($files.Count -ne ($entries.Count + 4 + $engineFiles.Count)) { throw 'Unexpected package contents.' }
    if ((Get-FileHash -LiteralPath (Join-Path $stage 'DirectML.dll')).Hash -ne $dllHash) {
        throw 'Staged DirectML hash mismatch.'
    }
    $archive = Join-Path $qa "$name.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $archive, [IO.Compression.CompressionLevel]::Optimal, $true)
    [IO.Compression.ZipFile]::ExtractToDirectory($archive, $check)
    $expanded = Join-Path $check $name
    $copy = Join-Path $expanded 'molvi-desktop.exe'
    if ((Get-FileHash -LiteralPath $copy).Hash -ne $expected) { throw 'EXE hash mismatch after extraction.' }
    if ((Get-ChildItem -LiteralPath $expanded -File -Recurse).Count -ne $files.Count) { throw 'File count mismatch.' }
    foreach ($file in $files) {
        $relative = [IO.Path]::GetRelativePath($stage, $file.FullName)
        if ((Get-FileHash -LiteralPath $file.FullName).Hash -ne (Get-FileHash -LiteralPath (Join-Path $expanded $relative)).Hash) {
            throw "Archive mismatch: $relative"
        }
    }
    $profileDir = New-Item -ItemType Directory -Path (Join-Path $qa 'profile')
    $process = Start-Process -FilePath $copy -WorkingDirectory $expanded -WindowStyle Hidden -PassThru -ArgumentList '--ui-smoke' -Environment @{
        APPDATA = $profileDir.FullName
        LOCALAPPDATA = $profileDir.FullName
    }
    if (!$process.WaitForExit(45000)) {
        $process.Kill()
        throw 'UI smoke check timed out.'
    }
    if ($process.ExitCode -ne 0) { throw "UI smoke check failed: $($process.ExitCode)" }
    $hash = (Get-FileHash -LiteralPath $archive).Hash.ToLowerInvariant()
    New-Item -ItemType Directory -Path $output | Out-Null
    Copy-Item -LiteralPath $archive -Destination $output
    if ((Get-FileHash -LiteralPath (Join-Path $output "$name.zip")).Hash -ne $hash) { throw 'ZIP copy failed.' }
    "$hash  $name.zip" | Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS.txt') -Encoding ascii
    Write-Host "Local candidate: $output"
    Write-Host "EXE SHA256: $expected"
    Write-Host "ZIP SHA256: $hash"
} finally {
    Pop-Location
}
