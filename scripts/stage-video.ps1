param([string]$CacheDirectory)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (-not $CacheDirectory) {
    $CacheDirectory = Join-Path $repo '.local\video-page-helper'
}
$cache = (New-Item -ItemType Directory -Path $CacheDirectory -Force).FullName
$ytDlpRelease = 'https://github.com/yt-dlp/yt-dlp/releases/download/2026.10.26'
$denoRelease = 'https://github.com/denoland/deno/releases/download/v2.9.8'

function Get-VerifiedVideoAsset([string]$Url, [string]$Name, [string]$Sha256) {
    $path = Join-Path $cache $Name
    if ((Test-Path -LiteralPath $path -PathType Leaf) -and
        (Get-FileHash -LiteralPath $path).Hash -eq $Sha256) {
        return $path
    }
    $pending = "$path.download"
    & curl.exe -fLsS --retry 2 --max-time 420 $Url -o $pending
    if ($LASTEXITCODE -ne 0 -or (Get-FileHash -LiteralPath $pending).Hash -ne $Sha256) {
        throw "Could not verify the upstream $Name download."
    }
    Move-Item -LiteralPath $pending -Destination $path -Force
    return $path
}

$ytDlp = Get-VerifiedVideoAsset "$ytDlpRelease/yt-dlp.exe" 'yt-dlp.exe' 'F5389D3698ECDE4EF06F4E6B1CE0294FE9AC1396228C8990B8D3416D6D177A7D'
$denoArchiveHash = 'CBA84B26E0DF5AE7F74FC66B86A95B866872A86292EBD84FA1E959927EDD93BF'
$denoHash = '924397800533D3EB0ED0C889B20AD70E18B970D93ACD8135BC043F425E528266'
$deno = Join-Path $cache 'deno.exe'
if (-not (Test-Path -LiteralPath $deno -PathType Leaf) -or (Get-FileHash -LiteralPath $deno).Hash -ne $denoHash) {
    $denoArchive = Get-VerifiedVideoAsset "$denoRelease/deno-x86_64-pc-windows-msvc.zip" 'deno.zip' $denoArchiveHash
    & tar.exe -xf $denoArchive -C $cache deno.exe
    if ($LASTEXITCODE -ne 0 -or (Get-FileHash -LiteralPath $deno).Hash -ne $denoHash) {
        throw 'Could not verify the extracted Deno runtime.'
    }
}

foreach ($profile in @('debug', 'release')) {
    foreach ($bin in @("target\$profile", "apps\desktop\src-tauri\target\$profile")) {
        $target = Join-Path $repo "$bin\video"
        New-Item -ItemType Directory -Path $target -Force | Out-Null
        Copy-Item -LiteralPath $ytDlp,$deno -Destination $target -Force
    }
}
Write-Output 'Staged verified, separate video lookup tools beside the local IDMXL build.'
