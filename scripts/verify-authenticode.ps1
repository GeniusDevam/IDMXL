param([Parameter(Mandatory)][string]$Installer,[Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{40}$')][string]$Thumbprint)
# Started from a PowerShell 7 window, this process inherits module folders that
# Windows PowerShell cannot use. Its own are all these commands need.
$env:PSModulePath=Join-Path $PSHOME 'Modules'
$ErrorActionPreference='Stop'
$signature=Get-AuthenticodeSignature -LiteralPath $Installer
if ($signature.Status -ne 'Valid' -or $null -eq $signature.SignerCertificate -or $signature.SignerCertificate.Thumbprint -ne $Thumbprint) { exit 1 }
exit 0
