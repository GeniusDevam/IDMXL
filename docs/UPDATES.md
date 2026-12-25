# Updates

**Check for updates**, in the sidebar, does the whole job. It asks the project's release page for a newer version, downloads it, checks it, installs it and opens IDMXL again. Nothing is contacted until the button is clicked.

- Downloads keep running while the update is fetched. If any are still running when it is ready, IDMXL asks before restarting. With nothing running, it goes ahead.
- After the restart, the queue and the downloads that were running continue. A website that cannot resume starts that file again.
- If the installation fails, the previous version is put back and opened, and the window says so.
- The separately installed video lookup tools (`video` folder) are neither included nor changed.

## What makes an update trustworthy

Releases are published on GitHub: an installer and `stable.json`, a short description signed with the project's Ed25519 key. The public half of that key and the address are in `crates/engine/release.json`, which is built into the engine. An update is installed only when all of this holds:

- the description's signature matches that key, and it is for this product, channel and Windows x64;
- its version is higher than the one running, and it is not older than a description this PC has already accepted;
- it was issued in the past and has not expired (one year; the app accepts at most 400 days);
- the installer has exactly the signed size and SHA-256, checked after the download and again right before it runs.

Installers are **not signed with a Windows publisher certificate**, because the project has none. A person who downloads the installer in a browser therefore sees a SmartScreen warning. Updates do not depend on it: their trust comes from the signature above. If a certificate is bought later, add its `certificate_thumbprint` to `release.json` and sign the installers; the app and the installer step then also require that publisher.

Someone who controls the signing key, or malware already running under the same Windows account, is outside this protection.

## Publish a version

1. Describe it in `docs/releases/<version>.md`. This text appears in the app and on GitHub.
2. Run the tests (`scripts/test.ps1 -Faults -Protocols -Media -Torrents`) and commit.
3. Run `scripts/release.ps1 -Version <version> -Publish`.

The script writes the version number everywhere, commits it, builds the installer, signs its description, pushes the branch, creates the GitHub release and reads it back. Without `-Publish` it only builds and signs, into `.local/release/<version>`. The build needs the prepared media helpers (MEDIA-BUILD.md). Regenerate the shipped licence notices with `scripts/sbom.ps1` when dependencies change.

Everything on the release page is public.

## The signing key

`scripts/release.py create-key` made the key once. It is in `%USERPROFILE%\.idmxl\release-signing-key.bin`, outside the repository, encrypted by Windows for the account that created it.

**Keep a backup.** If the key is lost, installed copies cannot accept new releases and each needs one manual installation. `python scripts/release.py backup-key <file>` asks for a password and writes an encrypted copy to keep somewhere else. `restore-key <file>` brings it back on a new PC or Windows account.

Replacing the key works only through an update signed with the old one.

## How the installation runs

The engine downloads into `updates/download-<hash>` in the profile, so an interrupted download continues. The app then notes what is running, pauses it, waits for the engine to be idle, and saves a recovery copy: the database, the app, the engine and the media helpers, with a protected receipt. It starts `install-update.ps1` and closes.

That script waits for the app to exit, checks the installer again, ends leftover helpers from the installed folder and copies the whole folder. It runs the installer silently and gives it ten minutes, then checks that the new engine and app report the expected version. The installer is started directly, not opened as Explorer would: IDMXL marks every download as coming from the internet, and Windows would hold a marked file behind a prompt while the app is closed. The checks above take the place of that prompt. On any failure it copies the previous folder back. Either way it opens IDMXL and leaves `install-result.json` in the recovery folder. The app passes `-ExecutionPolicy Bypass` for its own bundled scripts, because Windows refuses all scripts by default. That applies to those processes only.

The three newest recovery copies are kept. To go back by hand, run `idmxl update-recover <recovery folder>`: it validates the receipt and creates a **new** profile from the saved history. Start `<recovery folder>/previous/idmxl-desktop.exe` with `IDMXL_STATE_DIR` set to the returned path. The current history is not touched. Recovery copies contain protected download secrets; do not attach them to reports.
