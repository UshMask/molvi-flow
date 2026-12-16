# Explicit opt-in. The certificate and its private key stay in the user's Windows store.
param([Parameter(Mandatory)][string]$File,
      [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$Thumbprint)
$ErrorActionPreference = 'Stop'
$cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$Thumbprint"
if (!$cert.HasPrivateKey -or !$cert.Verify()) { throw 'Code signing certificate not valid or not trusted' }
$tool = (Get-Command signtool.exe -CommandType Application).Source
& $tool sign /sha1 $Thumbprint /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $File
if ($LASTEXITCODE) { throw 'Code signing failed' }
$result = Get-AuthenticodeSignature -LiteralPath $File
if ($result.Status -ne 'Valid' -or $result.SignerCertificate.Thumbprint -ne $Thumbprint -or !$result.TimeStamperCertificate) {
    throw 'Windows signature or timestamp verification failed'
}
