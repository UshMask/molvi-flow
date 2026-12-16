# Windows publisher identity, independent of the Ed25519 update key.
[CmdletBinding(DefaultParameterSetName='Sign')]
param(
    [Parameter(Mandatory, ParameterSetName='Sign')][string]$File,
    [Parameter(Mandatory, ParameterSetName='Sign')]
    [Parameter(ParameterSetName='Check')]
    [ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Thumbprint,
    [Parameter(Mandatory, ParameterSetName='Check')][switch]$Check
)
$ErrorActionPreference = 'Stop'
$kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
$tool = Get-ChildItem -Path "$kits\*\x64\signtool.exe" -File -ErrorAction SilentlyContinue |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1 -ExpandProperty FullName
if (!$tool) { $tool = (Get-Command signtool.exe -CommandType Application).Source }
$publisher = Get-AuthenticodeSignature -LiteralPath $tool
if ($publisher.Status -ne 'Valid' -or $publisher.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation,') {
    throw 'Install the Microsoft Windows SDK signing tools.'
}
$available = foreach ($scope in 'CurrentUser','LocalMachine') {
    foreach ($cert in Get-ChildItem -Path "Cert:\$scope\My" -CodeSigningCert) {
        if ($Thumbprint -and $cert.Thumbprint -ne $Thumbprint) { continue }
        if ($cert.HasPrivateKey -and $cert.NotBefore -le (Get-Date) -and $cert.NotAfter -gt (Get-Date) -and
            $cert.Subject -ne $cert.Issuer -and $cert.Verify()) {
            [pscustomobject]@{ Store=$scope; Subject=$cert.Subject; Thumbprint=$cert.Thumbprint; Expires=$cert.NotAfter }
        }
    }
}
if ($Check) { Write-Host "SignTool: $tool" }
if (!$available) { throw 'No matching trusted Code Signing certificate with a private key in Windows.' }
if ($Check) { $available; return }

$target = (Resolve-Path -LiteralPath $File).Path
if ([IO.Path]::GetExtension($target) -notin '.exe','.msi') { throw 'Expected an EXE or MSI.' }
$storeArgs = @('/s','My')
if (@($available)[0].Store -eq 'LocalMachine') { $storeArgs += '/sm' }
& $tool sign @storeArgs /sha1 $Thumbprint /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $target
if ($LASTEXITCODE) { throw 'Code signing failed' }
& $tool verify /pa /all /tw $target
if ($LASTEXITCODE) { throw 'SignTool verification failed' }
$result = Get-AuthenticodeSignature -LiteralPath $target
if ($result.Status -ne 'Valid' -or $result.SignerCertificate.Thumbprint -ne $Thumbprint -or !$result.TimeStamperCertificate) {
    throw 'Windows signature or timestamp verification failed'
}
