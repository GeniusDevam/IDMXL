param([Parameter(Mandatory)][string]$Installer,[Parameter(Mandatory)][string]$InstalledDirectory,[Parameter(Mandatory)][string]$RecoveryDirectory,
  [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$Sha256,[Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
  [ValidatePattern('^([a-fA-F0-9]{40})?$')][string]$Thumbprint,[int]$ParentProcessId,[int]$InstallerSeconds=600)
# Runs detached while IDMXL is closed. Whatever happens, IDMXL opens again at the
# end: the new version, or the previous one put back exactly as it was.
# Started from a PowerShell 7 window, this process inherits module folders that
# Windows PowerShell cannot use. Its own are all these commands need.
$env:PSModulePath=Join-Path $PSHOME 'Modules'
$ErrorActionPreference='Stop'
$app=Join-Path $InstalledDirectory 'idmxl-desktop.exe'
$engine=Join-Path $InstalledDirectory 'idmxl.exe'
$previous=Join-Path $RecoveryDirectory 'installed'
$saved=$false
function Write-Result([hashtable]$Result) {
    $Result | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $RecoveryDirectory 'install-result.json') -Encoding UTF8
}
function Copy-Folder([string]$From,[string]$To) {
    # The separately installed video tools are large and no installer touches them.
    & (Join-Path $env:SystemRoot 'System32\robocopy.exe') $From $To /E /XD (Join-Path $From 'video') /R:10 /W:1 /NP /NFL /NDL /NJH /NJS | Out-Null
    if ($LASTEXITCODE -ge 8) { throw 'Files could not be copied.' }
}
function Stop-Helpers {
    # Browser hosts, workers and media tools end by themselves or resume safely
    # later. Any that remain would keep their files from being replaced.
    # The limits are generous because the computer may be busy.
    $prefix=[IO.Path]::GetFullPath($InstalledDirectory).TrimEnd('\')+'\'
    $polite=(Get-Date).AddSeconds(5)
    $limit=(Get-Date).AddSeconds(90)
    while ($true) {
        $left=@(Get-Process -Name 'idmxl*','ffmpeg','ffprobe','yt-dlp','deno' -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and $_.Path.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase) })
        if (-not $left.Count) { return }
        if ((Get-Date) -gt $limit) { throw 'IDMXL is still running.' }
        # The window itself is never forced to close.
        if ((Get-Date) -gt $polite) { $left | Where-Object { $_.Path -ne $app } | Stop-Process -Force -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 200
    }
}
try {
    if ($ParentProcessId -gt 0) { Wait-Process -Id $ParentProcessId -Timeout 120 -ErrorAction SilentlyContinue }
    if ($ParentProcessId -gt 0 -and (Get-Process -Id $ParentProcessId -ErrorAction SilentlyContinue)) { throw 'The app did not exit.' }
    if ((Get-FileHash -LiteralPath $Installer -Algorithm SHA256).Hash -ne $Sha256) { throw 'Installer changed.' }
    if ($Thumbprint) {
        $signature=Get-AuthenticodeSignature -LiteralPath $Installer
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ne $Thumbprint) { throw 'Installer trust check failed.' }
    }
    Stop-Helpers
    Copy-Folder $InstalledDirectory $previous
    $saved=$true
    # Without the engine, a browser cannot start a new helper in the middle of this.
    Remove-Item -LiteralPath $engine -Force
    Stop-Helpers
    # Start-Process opens a file the way Explorer does. For a file marked as coming
    # from the internet, that waits behind a prompt while IDMXL is closed. This file
    # was just checked against the signed release, and the user chose to install it.
    # NSIS requires /D last and consumes the remaining unquoted directory text.
    $start=New-Object System.Diagnostics.ProcessStartInfo $Installer,"/S /UPDATE /D=$InstalledDirectory"
    $start.UseShellExecute=$false
    $start.CreateNoWindow=$true
    $process=[System.Diagnostics.Process]::Start($start)
    if (-not $process.WaitForExit($InstallerSeconds*1000)) {
        & (Join-Path $env:SystemRoot 'System32\taskkill.exe') /PID $process.Id /T /F | Out-Null
        throw 'The installer did not finish.'
    }
    if ($process.ExitCode -ne 0) { throw 'Installer returned a failure.' }
    if (-not (Test-Path -LiteralPath $engine) -or "$(& $engine --version)" -notmatch ('(^|\s)'+[regex]::Escape($Version)+'$')) { throw 'The new engine is not in place.' }
    if ((Get-Item -LiteralPath $app).VersionInfo.ProductVersion -notmatch ('^'+[regex]::Escape($Version)+'(\.0)?$')) { throw 'The new app is not in place.' }
    if ($Thumbprint) {
        $installedSignature=Get-AuthenticodeSignature -LiteralPath $app
        if ($installedSignature.Status -ne 'Valid' -or $installedSignature.SignerCertificate.Thumbprint -ne $Thumbprint) { throw 'Installed app trust check failed.' }
    }
    Write-Result @{status='installed';version=$Version}
    Remove-Item -LiteralPath $previous -Recurse -Force -ErrorAction SilentlyContinue
} catch {
    $reason="$_"
    $restored=$true
    if ($saved) {
        try { Stop-Helpers; Copy-Folder $previous $InstalledDirectory } catch { $restored=$false }
    }
    Write-Result @{status='failed';reason=$reason;previous_version_restored=$restored;recovery='The download history was not changed. A copy of it and of the previous app is in this folder.'}
    if (Test-Path -LiteralPath $app) { Start-Process -FilePath $app -WorkingDirectory $InstalledDirectory }
    exit 1
}
Start-Process -FilePath $app -WorkingDirectory $InstalledDirectory
