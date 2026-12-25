# Build one signed version, and with -Publish offer it to every installed copy.
#
#   1. Write what is new in docs\releases\<version>.md and commit your work.
#   2. scripts\release.ps1 -Version 0.4.1            builds and signs it, publishes nothing
#   3. scripts\release.ps1 -Version 0.4.1 -Publish   also commits the version number, pushes, and releases
param([Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,[switch]$Publish,[string]$MediaBuildDirectory)
$ErrorActionPreference='Stop'
$releaseRepo=Split-Path -Parent $PSScriptRoot
$authority=Get-Content -LiteralPath (Join-Path $releaseRepo 'crates\engine\release.json') -Raw | ConvertFrom-Json
if ($authority.endpoint -notmatch '^https://github\.com/([\w.-]+/[\w.-]+)/releases/latest/download/stable\.json$') { throw 'The release address in crates\engine\release.json is not a GitHub release page.' }
$repository=$Matches[1]
$notes=Join-Path $releaseRepo "docs\releases\$Version.md"
if (-not (Test-Path -LiteralPath $notes)) { throw "Describe this version in docs\releases\$Version.md first." }
# The torrent build environment usually has the signing library already.
$python=@('.local\release-tools','.local\torrent-build') | ForEach-Object { Join-Path $releaseRepo "$_\Scripts\python.exe" } |
    Where-Object { (Test-Path -LiteralPath $_) -and $(& $_ -c 'import importlib.util,sys;sys.exit(not importlib.util.find_spec(\"cryptography\"))'; $LASTEXITCODE -eq 0) } | Select-Object -First 1
if (-not $python) {
    & python -m venv (Join-Path $releaseRepo '.local\release-tools')
    if ($LASTEXITCODE -ne 0) { throw 'Python 3.12 or newer is required to sign a release.' }
    $python=Join-Path $releaseRepo '.local\release-tools\Scripts\python.exe'
    & $python -m pip install --quiet -r (Join-Path $PSScriptRoot 'requirements-release.txt')
    if ($LASTEXITCODE -ne 0) { throw 'The signing tools could not be installed.' }
}
function Invoke-Step([string]$Program,[string[]]$Arguments,[string]$Problem) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw $Problem }
}
Push-Location $releaseRepo
try {
    if ($Publish) {
        if (git status --porcelain) { throw 'Commit or set aside your changes first, so the release matches the published source.' }
        Invoke-Step 'gh' @('auth','status') 'Sign in to GitHub with: gh auth login'
        if (git ls-remote --tags origin "refs/tags/v$Version") { throw "Version $Version was already published. Choose a higher one." }
    }
    Invoke-Step $python @('scripts\release.py','set-version',$Version) 'The version number could not be set.'
    if ($Publish -and (git status --porcelain)) {
        Invoke-Step 'git' @('commit','--quiet','--all','-m',"Release IDMXL $Version") 'The version number could not be committed.'
    }
    $started=Get-Date
    $output=Join-Path $releaseRepo ".local\release\$Version"
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    # Keep the pinned installer tools with the build instead of the user profile.
    $config=Join-Path $output 'tauri.json'
    [IO.File]::WriteAllText($config,'{"bundle":{"useLocalToolsDir":true}}')
    & (Join-Path $PSScriptRoot 'build.ps1') -Bundle -TauriConfig $config -MediaBuildDirectory $MediaBuildDirectory
    $name="IDMXL_${Version}_x64-setup.exe"
    $built=Get-Item -LiteralPath (Join-Path $releaseRepo "apps\desktop\src-tauri\target\release\bundle\nsis\$name")
    if ($built.LastWriteTime -lt $started) { throw 'The installer was not rebuilt.' }
    if ("$(& (Join-Path $releaseRepo 'target\release\idmxl.exe') --version)" -notmatch ([regex]::Escape($Version)+'$')) { throw 'The engine has a different version.' }
    $installer=Join-Path $output $name
    $description=Join-Path $output 'stable.json'
    Copy-Item -LiteralPath $built.FullName -Destination $installer -Force
    Invoke-Step $python @('scripts\release.py','sign','--installer',$installer,'--version',$Version,'--url',"https://github.com/$repository/releases/download/v$Version/$name",'--notes-file',$notes,'--output',$description) 'The release was not signed.'
    if (-not $Publish) { Write-Output "Ready in $output. Nothing has been published."; return }
    if (git status --porcelain) { throw 'The build changed tracked files. Nothing has been published.' }
    $commit=(git rev-parse HEAD).Trim()
    Invoke-Step 'git' @('push','origin','HEAD') 'The source could not be pushed. Nothing has been published.'
    # GitHub shows the release only after both files have arrived.
    Invoke-Step 'gh' @('release','create',"v$Version",$installer,$description,'--repo',$repository,'--target',$commit,'--title',"IDMXL $Version",'--notes-file',$notes,'--latest') 'GitHub did not accept the release.'
    $check=Join-Path $output 'published.json'
    Invoke-Step 'curl.exe' @('-fsSL','--retry','5','--retry-all-errors','-o',$check,$authority.endpoint) 'The release exists, but its description could not be read back.'
    if ((Get-FileHash -LiteralPath $check).Hash -ne (Get-FileHash -LiteralPath $description).Hash) { throw 'GitHub still serves an older description. Check again in a few minutes.' }
    Write-Output "IDMXL $Version is published. Installed copies get it with Check for updates."
} finally { Pop-Location }
