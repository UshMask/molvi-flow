# Package the pinned Windows x64 CPU backend alongside molvi-desktop.exe.
# Offline: .\scripts\prepare-local-ai.ps1 -AppDir dist\app -ArchivePath llama.zip -LicensePath LICENSE
# Omit one or both source paths to download the corresponding GitHub assets.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][Alias('AppDirectory')][string]$AppDir,
    [string]$ArchivePath,
    [string]$LicensePath
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

$tag = 'b13171'
$archiveUrl = "https://github.com/ggml-org/llama.cpp/releases/download/$tag/llama-$tag-bin-win-cpu-x64.zip"
$licenseUrl = "https://raw.githubusercontent.com/ggml-org/llama.cpp/$tag/LICENSE"
$archiveHash = '5D91F747A77F5418BA825EC7F6B7A51C31FDBADA720A51AD6BA3C3982525FBEF'
$licenseHash = '94F29BBED6A22C35B992C5C6EBF0E7C92F13B836B90F36F461C9CF2F0F1D010D'
# CPU backends are selected dynamically on the receiving computer.
$members = @(
    'llama-server.exe', 'llama-server-impl.dll', 'llama-common.dll', 'llama.dll', 'mtmd.dll',
    'ggml-base.dll', 'ggml.dll', 'libomp.dll', 'LICENSE-LLVM-OpenMP',
    'ggml-cpu-alderlake.dll', 'ggml-cpu-cannonlake.dll', 'ggml-cpu-cascadelake.dll',
    'ggml-cpu-cooperlake.dll', 'ggml-cpu-haswell.dll', 'ggml-cpu-icelake.dll',
    'ggml-cpu-ivybridge.dll', 'ggml-cpu-piledriver.dll', 'ggml-cpu-sandybridge.dll',
    'ggml-cpu-sapphirerapids.dll', 'ggml-cpu-skylakex.dll', 'ggml-cpu-sse42.dll',
    'ggml-cpu-x64.dll', 'ggml-cpu-zen4.dll'
)

function Get-VerifiedLlamaAsset([string]$LocalFile, [string]$Uri, [string]$Expected, [string]$TempFile) {
    if ([string]::IsNullOrWhiteSpace($LocalFile)) {
        Invoke-WebRequest -Uri $Uri -UseBasicParsing -OutFile $TempFile
    } else {
        Copy-Item -LiteralPath $LocalFile -Destination $TempFile
    }
    if ((Get-FileHash -LiteralPath $TempFile -Algorithm SHA256).Hash -ne $Expected) {
        throw "SHA-256 mismatch for $Uri"
    }
}

$base = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($AppDir)
$base = [IO.Directory]::CreateDirectory($base).FullName
$destination = Join-Path $base 'local-ai'
$scratch = Join-Path $base ('.llama-' + [Guid]::NewGuid().ToString('N'))
$stage = Join-Path $scratch 'local-ai'
$archiveFile = Join-Path $scratch 'llama.zip'
$licenseFile = Join-Path $stage 'LICENSE-llama.cpp'
$null = [IO.Directory]::CreateDirectory($stage)
try {
    Get-VerifiedLlamaAsset $ArchivePath $archiveUrl $archiveHash $archiveFile
    Get-VerifiedLlamaAsset $LicensePath $licenseUrl $licenseHash $licenseFile
    $archive = [IO.Compression.ZipFile]::OpenRead($archiveFile)
    try {
        foreach ($name in $members) {
            $entry = $archive.GetEntry($name)
            if ($null -eq $entry -or $entry.Length -eq 0) { throw "Missing or empty $name" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $stage $name))
        }
    } finally {
        $archive.Dispose()
    }
    if (Test-Path -LiteralPath $destination) {
        # A second identical invocation is allowed. Refuse to overwrite any
        # other installation, models or files in the caller's directory.
        $expected = @($members) + 'LICENSE-llama.cpp'
        $existing = @(Get-ChildItem -LiteralPath $destination -Force)
        if ($existing.Count -ne $expected.Count) { throw "Use a clean app directory. Existing $destination differs." }
        foreach ($name in $expected) {
            $before = Get-FileHash -LiteralPath (Join-Path $destination $name) -Algorithm SHA256
            $after = Get-FileHash -LiteralPath (Join-Path $stage $name) -Algorithm SHA256
            if ($before.Hash -ne $after.Hash) { throw "Refusing to overwrite an existing $name" }
        }
    } else {
        $prefix = [IO.Path]::GetFullPath($base).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
        foreach ($path in @($stage, $destination)) {
            if (![IO.Path]::GetFullPath($path).StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
                throw "Package path outside the named app directory"
            }
        }
        [IO.Directory]::Move($stage, $destination)
    }
    Write-Output "Verified llama.cpp $tag Windows CPU x64 in $destination"
} finally {
    # Only remove files created by this invocation, without recursive deletion.
    if (Test-Path -LiteralPath $stage) {
        foreach ($name in (@($members) + 'LICENSE-llama.cpp')) {
            [IO.File]::Delete((Join-Path $stage $name))
        }
        [IO.Directory]::Delete($stage)
    }
    [IO.File]::Delete($archiveFile)
    [IO.Directory]::Delete($scratch)
}
