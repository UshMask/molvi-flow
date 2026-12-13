[CmdletBinding(DefaultParameterSetName='Measure')]
param(
    [Parameter(Mandatory, ParameterSetName='Measure', Position=0)]
    [string] $Manifest,
    [Parameter(ParameterSetName='Measure')]
    [ValidateSet('v3','v4','multilingual-v2')]
    [string] $Model='v3',
    [Parameter(ParameterSetName='Measure')]
    [string] $Language='auto',
    [Parameter(ParameterSetName='Measure')]
    [switch] $ValidateOnly,
    [Parameter(Mandatory, ParameterSetName='Test')]
    [switch] $Test
)

$ErrorActionPreference = 'Stop'
if (-not $Test) {
    $manifestPath = (Resolve-Path -LiteralPath $Manifest).Path
}
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if ($Test) {
        cargo test --offline --locked --quiet -p molvi-core --example asr_benchmark
    } else {
        $parameters = @('run','--locked','--offline','--quiet','-p','molvi-core','--example','asr_benchmark')
        if (-not $ValidateOnly) { $parameters += '--release' }
        $parameters += @('--', $manifestPath, $Model.ToLowerInvariant(), $Language.ToLowerInvariant())
        if ($ValidateOnly) { $parameters += '--validate' }
        & cargo @parameters
    }
    if ($LASTEXITCODE -ne 0) { throw "ASR benchmark failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}
