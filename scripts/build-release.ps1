# Windows desktop builds. The base directory is CARGO_TARGET_DIR or target\.
#   .\scripts\build-release.ps1                # full, release\molvi-desktop.exe
#   .\scripts\build-release.ps1 -Lite          # cloud only, lite\release\molvi-desktop.exe
#   .\scripts\build-release.ps1 -Public        # remap build paths and check the EXE
#   .\scripts\build-release.ps1 -Lite -Public  # both options together
# Publish only after a successful exit. If a dependency embeds absolute paths
# outside rustc, rebuild in a clean CI workspace with a neutral user profile.
param([switch]$Lite, [switch]$Public)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$oldTarget = $env:CARGO_TARGET_DIR
$oldFlags = $env:CARGO_ENCODED_RUSTFLAGS
$oldCxx = $env:CXXFLAGS
$oldEscaping = $env:CC_SHELL_ESCAPED_FLAGS

function Assert-PublicExecutable([string]$Path, [string]$ProfilePath, [string[]]$BuildPaths) {
    # Short account names can also be common words in Windows API names.
    $name = Split-Path -Leaf $ProfilePath
    $markers = $BuildPaths + @("\$name\", "\Users\$name")
    $bytes = [IO.File]::ReadAllBytes($Path)
    # UTF-16LE strings can start at odd byte offsets in a PE image.
    foreach ($offset in @(-1, 0, 1)) {
        if ($offset -eq -1) {
            $view = [Text.Encoding]::UTF8.GetString($bytes)
        } else {
            $view = [Text.Encoding]::Unicode.GetString($bytes, $offset, $bytes.Length - $offset)
        }
        $view = $view.Replace('/', '\')
        foreach ($marker in $markers) {
            if ($view.IndexOf($marker.Replace('/', '\'), [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw 'Private build path detected in EXE. Do not publish. Rebuild under a neutral CI profile.'
            }
        }
        $view = $null
    }
}

Push-Location -LiteralPath $root
try {
    $base = if ($oldTarget) {
        $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($oldTarget)
    } else {
        Join-Path $root 'target'
    }
    $env:CARGO_TARGET_DIR = if ($Lite) { Join-Path $base 'lite' } else { $base }

    if ($Public) {
        $profilePath = $env:USERPROFILE
        if (!$profilePath) { $profilePath = [Environment]::GetFolderPath('UserProfile') }
        if (!$profilePath) { throw 'Cannot determine user profile for a public build.' }

        # Cargo gives encoded flags priority. Preserve each existing argument,
        # including spaces, and use Cargo's whitespace convention for RUSTFLAGS.
        $separator = [char]31
        $flags = @()
        if ($oldFlags) { $flags += $oldFlags.Split($separator) }
        elseif ($env:RUSTFLAGS -match '\S') { $flags += $env:RUSTFLAGS.Trim() -split '\s+' }
        # The last matching prefix wins in rustc. Put more specific paths last.
        $prefixes = @(
            @{ From = $profilePath; To = '/build/home' }
            @{ From = $env:CARGO_HOME; To = '/build/cargo' }
            @{ From = $env:RUSTUP_HOME; To = '/build/rustup' }
            @{ From = $root; To = '/build/molviflow' }
            @{ From = $env:CARGO_TARGET_DIR; To = '/build/target' }
        )
        $buildPaths = @()
        foreach ($prefix in $prefixes) {
            if (!$prefix.From) { continue }
            $source = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($prefix.From)
            $buildPaths += $source
            foreach ($variant in @($source, $source.Replace('\', '/'), "\\?\$source")) {
                $flags += "--remap-path-prefix=$variant=$($prefix.To)"
            }
        }
        $env:CARGO_ENCODED_RUSTFLAGS = $flags -join $separator
        # KenLM uses __FILE__ in C++ headers. rustc path remapping cannot
        # rewrite these strings. Keep the final EXE check as a separate gate.
        if (!$Lite) {
            $mapping = "/pathmap:$profilePath=Z:\build\home"
            if ($profilePath -match '\s' -or $oldEscaping -eq '1') {
                $env:CC_SHELL_ESCAPED_FLAGS = '1'
                $mapping = "'" + $mapping.Replace("'", "'\''") + "'"
            }
            $env:CXXFLAGS = "$oldCxx /experimental:deterministic $mapping"
        }
    }

    $buildArgs = @('build', '--release', '--locked', '-p', 'molvi-desktop')
    if ($Lite) { $buildArgs += '--no-default-features' }
    & cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "Cargo build failed (exit $LASTEXITCODE)." }

    $out = Join-Path $env:CARGO_TARGET_DIR 'release\molvi-desktop.exe'
    if (!(Test-Path -LiteralPath $out -PathType Leaf) -or (Get-Item -LiteralPath $out).Length -eq 0) {
        throw 'Cargo did not produce the expected non-empty release EXE.'
    }
    if ($Public) {
        Assert-PublicExecutable $out $profilePath $buildPaths
        Write-Host 'Public build passed the private path check.'
    }
    $mode = if ($Lite) { 'Lite' } else { 'Full' }
    if ($Public) { Write-Host "$mode public build ready." }
    else { Write-Host "$mode build: $out" }
    if (!$Lite) { Write-Host 'Ship with DirectML.dll from the same release directory.' }
} finally {
    $env:CXXFLAGS = $oldCxx
    $env:CC_SHELL_ESCAPED_FLAGS = $oldEscaping
    $env:CARGO_ENCODED_RUSTFLAGS = $oldFlags
    $env:CARGO_TARGET_DIR = $oldTarget
    Pop-Location
}
