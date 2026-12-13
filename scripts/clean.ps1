# Cleanup helper for the Molviflow repository (ASCII-only on purpose: works in
# Windows PowerShell 5.1 and PowerShell 7 regardless of file encoding).
#
#   .\scripts\clean.ps1                 # junk: QA files in the target root, temp dirs,
#                                       #   legacy target-lite, old source archives.
#                                       #   Build caches (debug/release/lite) are kept.
#   .\scripts\clean.ps1 -Level debug    # junk + debug and lite build caches.
#   .\scripts\clean.ps1 -Level all      # junk + full target cleanup (cargo clean).
#   .\scripts\clean.ps1 -DryRun         # show the plan and total size, delete nothing.
#
# The script never touches anything outside the repository and never removes dist/
# (ready-to-ship artifacts), sources, .git, Cargo.lock or documentation.
[CmdletBinding()]
param(
    [ValidateSet('junk', 'debug', 'all')]
    [string]$Level = 'junk',
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = Join-Path $root 'target'

$script:plan = @()
$script:totalBytes = [int64]0

function Measure-PathBytes([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return [int64]0 }
    if (-not $item.PSIsContainer) { return [int64]$item.Length }
    $sum = (Get-ChildItem -LiteralPath $Path -Recurse -Force -File -ErrorAction SilentlyContinue |
        Measure-Object Length -Sum).Sum
    if ($null -eq $sum) { return [int64]0 }
    return [int64]$sum
}

function Add-Removal([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $bytes = Measure-PathBytes $Path
    $script:totalBytes += $bytes
    $script:plan += [pscustomobject]@{
        SizeMB = [double]($bytes / 1MB)
        Path   = $Path.Replace($root + '\', '')
    }
}

$busy = Get-Process -Name cargo, rustc, molvi-desktop, link -ErrorAction SilentlyContinue
if ($busy -and -not $DryRun) {
    Write-Warning ("Running now: {0}. Deleting caches during a build can break it." -f (($busy | ForEach-Object { $_.ProcessName }) -join ', '))
}

# --- 1. Junk inside the target root, or the whole target for level "all"
#        (equivalent to cargo clean). The "all" branch skips the per-item scan so
#        the reported total is not double-counted.
if ($Level -eq 'all') {
    Add-Removal $target
} elseif (Test-Path -LiteralPath $target) {
    $keep = @('debug', 'release', 'lite', '.rustc_info.json', 'CACHEDIR.TAG')
    Get-ChildItem -LiteralPath $target -Force -ErrorAction SilentlyContinue |
        Where-Object { $keep -notcontains $_.Name } |
        ForEach-Object { Add-Removal $_.FullName }
}

# --- 2. Legacy layout: separate target-lite (before the move to target\lite).
Add-Removal (Join-Path $root 'target-lite')

# --- 3. Old source archives: keep only the newest one.
$archives = @(Get-ChildItem -LiteralPath $root -File -Filter 'molviflow-src-*.zip' -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending)
if ($archives.Count -gt 1) {
    $archives | Select-Object -Skip 1 | ForEach-Object { Add-Removal $_.FullName }
}

# --- 4. Level "debug": debug and lite build caches.
if ($Level -eq 'debug') {
    Add-Removal (Join-Path $target 'debug')
    Add-Removal (Join-Path $target 'lite')
}

# --- Report the plan, then delete.
if ($script:plan.Count -eq 0) {
    Write-Host "Nothing to clean ($Level): no junk found."
    return
}

$script:plan |
    Sort-Object SizeMB -Descending |
    Select-Object @{n = 'Size, MB'; e = { '{0:N1}' -f $_.SizeMB }}, Path |
    Format-Table -AutoSize

$totalMB = $script:totalBytes / 1MB
$totalGB = $script:totalBytes / 1GB
$prefix = if ($DryRun) { 'DRY-RUN. ' } else { '' }
Write-Host ('{0}Will free: {1:N1} MB ({2:N2} GB), items: {3}' -f $prefix, $totalMB, $totalGB, $script:plan.Count)

if ($DryRun) {
    Write-Host "Run without -DryRun to delete."
    return
}

foreach ($entry in $script:plan) {
    $path = Join-Path $root $entry.Path
    Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
}

# Files held open by another process (e.g. a running e2e harness) cannot be
# deleted on Windows, so report what is still there instead of pretending success.
$left = @($script:plan | Where-Object { Test-Path -LiteralPath (Join-Path $root $_.Path) })
if ($left.Count -gt 0) {
    Write-Warning ("Could not remove {0} object(s) - probably locked by a running process:" -f $left.Count)
    $left | ForEach-Object { Write-Warning ("  {0}" -f $_.Path) }
} else {
    Write-Host ('Done: freed {0:N2} GB.' -f $totalGB)
}
if ($Level -eq 'all') {
    Write-Host "Next full build takes ~3-5 minutes; lite build: .\scripts\build-release.ps1 -Lite"
}
