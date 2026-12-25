# IDMXL

**A Windows download manager for files, torrents and supported video/audio streams.** IDMXL combines a desktop interface, a persistent download queue, safe resume checks and optional browser integration. It uses a Rust/libcurl engine with a Tauri/React interface.

**Status: 0.4.0 development preview for Windows 11 x64.** Everyday downloads and a defined media subset are implemented. This is an independent project; it is not affiliated with Internet Download Manager and does not provide full IDM feature parity.

## Features

| Area | What IDMXL supports |
| --- | --- |
| File downloads | HTTP/HTTPS links, a single-request mode for uncertain or one-use links, and up to eight concurrent requests for safely reusable links. New reusable jobs default to a ceiling of four. |
| Pause and recovery | Persistent checkpoints, process-crash recovery, automatic waiting/resume after server throttling, and validation of saved data before resume. Sources without safe range support restart as a single stream. |
| Connection controls | Automatic or fixed connection counts, saved retry budgets, request/failure counters, per-file and queue speed limits. |
| Queues and schedules | Named queues, priorities, scheduled starts/deadlines and recurring weekday or overnight hours. One HTTP/media file runs at a time; torrents have their own configurable parallel queue. |
| Link import | Multiple links, Ctrl+V and text/link drops, review before adding, file-type folder rules and collision-safe filenames. |
| Expired links | Replace a file URL; retain saved bytes only when the original trusted hash and strict resource-identity checks allow it. |
| Verification | Whole-file SHA-256 overlaps downloading; optional expected hash, no silent overwrites and Windows Internet-zone metadata for completed downloads. |
| Desktop controls | Searchable history, progress/speed/ETA, light/dark themes, reveal in folder, tray support and background downloads after closing the interface. |
| Locations and file actions | Native save-location confirmation, suggested default after four uses, editable default and paused file destinations, immediate retry, confirmed file deletion and confirmed Pause/Cancel/Delete all. |
| Completion alerts | Optional Windows notifications while the interface is running; disabled by default. |
| Browser integration | An unpacked extension for Edge and Chrome: native capture over 1 MB, session-aware GET transfers, one destination chooser, independent progress and controls, torrent/magnet handoff and media discovery. No capture receipt popup or continuing Chrome transfer after successful handoff. |
| Torrents | Magnet links, local/URL torrent files, v1/v2/hybrid, file selection and priorities, trackers, DHT/PEX/LSD, TCP/uTP, encryption, web seeds, parallel queues, seeding limits, background pause/resume and crash recheck, relocation, export and creation. [Torrent guide](docs/TORRENTS.md). |
| Video grabber | Detect direct videos and supported HLS/DASH streams in the browser. With the video-page tools, look up YouTube tracks and try other HTTPS video pages. Choose the available quality, audio and save location. [Video guide](docs/VIDEO-GRABBER.md). |
| Video and audio | Direct media, restricted clear HLS VOD and static DASH; exact track selection, audio-only output and verified assembly without re-encoding or upscaling. |
| Local state | SQLite history and Windows user-scoped protection for source URLs. Python is not required to run the built application. |

The native engine groups larger HTTP ranges while retaining 1 MiB recovery
blocks, uses a bounded background disk writer, batches durable checkpoints,
and refills idle request slots immediately. Large-file requests can reach 128 MiB.
On Windows, safely owned and validated staging data stays reusable across ordinary
server waits, avoiding repeated full-prefix scans. Process restarts and changed
resources still require validation.
See [performance design and reproducible benchmarks](docs/PERFORMANCE.md).
See [automatic server recovery](docs/RECOVERY.md) for cooldowns, recovery limits
and the controls available while waiting.
Speed depends on the source and connection; a universal advantage over IDM has
not been established. In the [latest 14 GB comparison](docs/SPEED-RESULTS.md),
IDMXL completed in **26 min 57 s versus IDM's 32 min 03 s**, using **15.91% less
time** in one same-session pair. Both files passed independent SHA-256 and ZIP
integrity checks and were deleted. IDMXL used one sequential stream in this run;
this result alone does not prove the benefit of its range optimizations.
The [earlier slower recovery run](docs/RECOVERY-RESULTS.md) remains documented.

See [the capture and torrent update](docs/CAPTURE-TORRENTS.md) for the new workflow and current verification results.

## Get started

Prebuilt installers are on the [releases page](https://github.com/GeniusDevam/IDMXL/releases/latest). They have no Windows publisher certificate, so Windows may warn about them. After that, **Check for updates** in the app installs new versions. You can also build from source using the steps below.

### Requirements

- Windows 11 x64. Local NTFS folders are the qualified storage target.
- Git and Rust/rustup, with Cargo available in your terminal. The repository pins Rust **1.99.0**.
- Microsoft C++ Build Tools with the **Desktop development with C++** workload and a Windows SDK.
- Node.js **22.12 or newer in the 22.x series**, including npm.
- Microsoft Edge WebView2 Runtime for the desktop interface.
- Python **3.12 or newer** for building the bundled torrent worker. Python is bundled with the finished app; end users do not need to install it.
- Internet access for the initial dependency and media-tool builds. The media script downloads pinned source/compiler archives and verifies their hashes.

### Build and launch

Open PowerShell in the folder where you want the source code, then run:

```powershell
git clone https://github.com/GeniusDevam/IDMXL.git
cd IDMXL

# Build the controlled media tools, then the application.
.\scripts\media-build.ps1 -BuildDirectory .\.local\media-build
.\scripts\build.ps1 -Release -MediaBuildDirectory .\.local\media-build

# Open the desktop app.
.\scripts\start.ps1 -Release
```

The first build compiles native dependencies and can take a while. These commands use a normal installed Rust toolchain; no development workspace outside the clone is required. If your organization's PowerShell policy blocks local scripts, follow its approved procedure.

After building, you can also double-click **Start-IDMXL.cmd** in the repository folder. It opens the release build when present, otherwise the debug build.

To create a per-user Windows installer:

```powershell
.\scripts\build.ps1 -Bundle -MediaBuildDirectory .\.local\media-build
```

The installer is written under `apps/desktop/src-tauri/target/release/bundle/nsis/`. Review the [release checklist](docs/RELEASE-CHECKLIST.md) and [dependency record](docs/DEPENDENCIES.md) before distributing a binary.

### Download your first file

1. Choose **New download**, paste a direct HTTP/HTTPS file link and choose its destination.
2. Leave the reusable-link option off for unknown or one-use links. Enable it only when the source permits probing and repeated requests.
3. Add the download, then start it or start its queue. If the queue is already running, an eligible new job can start immediately.
4. Open a file's details to adjust connections, retries, speed, queue, priority or schedule. Use **Import links** for multiple files or **Download media** for supported media sources.

Closing the window hides the interface to the tray while the worker continues. **About this preview → Exit interface — keep downloads running** exits the interface without stopping its worker. Reopen IDMXL to see progress or completed history. Downloaded applications are never launched automatically.

History and settings are stored in `%LOCALAPPDATA%\IDMXL`. Downloaded files stay in the destinations you choose. Canceling a native engine job preserves its partial files. Torrents preserve their pieces and verify them when recovering from an unclean shutdown.

The app offers **Change default folder**, per-file location changes for paused native file jobs, **Retry now**, confirmed **Delete file from PC**, and confirmed **Pause all / Cancel all / Delete all files**. Native browser captures ask where to save before starting; a folder becomes the suggested default after four confirmed uses. See the [download controls guide](docs/DOWNLOAD-CONTROLS.md) for cancellation, file-deletion and browser-transfer details.

## Connect Edge or Chrome

Load `extensions/edge` as an unpacked extension in an Edge or Chrome development profile, copy its extension ID and register the native host for that browser. The folder works with both browsers; Chrome registration uses `-Browser Chrome`. The [browser setup guide](docs/BROWSER-HANDOFF.md) gives the exact commands and permission details.

Right-click a public file link and choose **Queue link in IDMXL**. The application must be built or installed and registered with that exact extension ID. Run registration from a normal Windows PowerShell session. Restart the browser fully after setup if its connection check cannot find the host.

For videos, enable **Video detection** in the extension, reload the video page and start playback. Click **Download video with IDMXL**, choose quality/audio, then **Choose location & download**. IDMXL opens and starts its queue after you confirm the location. Use **Videos in this tab** in the extension when the overlay is unavailable. See [supported formats, limitations and tests](docs/VIDEO-GRABBER.md).

For automatic capture, open extension **0.4.0**, choose **Enable automatic capture** and approve its existing download/site permissions if needed. Reload an already loaded extension after updating its files.

Files over **1,000,000 bytes** use a two-phase native handoff. IDMXL asks for the destination; Cancel or closing that chooser cancels the download. After preparation succeeds, Chrome's transfer is canceled and its history entry is removed before the IDMXL worker starts. The desktop opens automatically. There is no extra “Download captured” receipt window. App and extension controls operate the independent native transfer.

Observed GET request cookies and permitted headers can be used on the **same original origin only**, protected with Windows DPAPI on disk. Servers without strong ETags can use a sequential transfer; safely identified range transfers retain acceleration and verified resume. Chrome-only POST bodies, blob/data URLs, incognito downloads, safety approvals and downloads that cannot be verified for native replay remain in Chrome, without being presented as successful captures.

Torrent files are captured at any size. Magnet clicks and torrent context-menu links open IDMXL's file/folder review. The separate torrent worker starts payload downloads only after confirmation. See [torrent controls](docs/TORRENTS.md) and [capture qualification](docs/CAPTURE-TORRENTS.md).

The current isolated Chromium tests exercise real native messaging, strong/no-ETag/session-cookie/unknown-size captures, independent extension controls and cancellation. They use a separate test profile and generated payloads; they do not inspect the user's browsing history. Wider real-site and browser-store qualification remains open.

## Supported scope and limitations

- Media support is limited to the formats and manifest rules in [MEDIA.md](docs/MEDIA.md). DRM, encrypted/live streams, browser-session media extraction, blob-only players, arbitrary video-site extraction and playlists are unsupported. No universal codec/HDR or 8K compatibility is claimed.
- Schedules require a logged-in user and a running queue worker. They do not wake a sleeping PC. Strict quotas and metered-network policies are not implemented.
- FTP, website crawling, synchronization, proxy/authentication adapters and ZIP preview are outside this release.
- Installers have no Windows publisher certificate. Updates are verified with the project's own signature; see [updates](docs/UPDATES.md).
- Clean-machine installation/upgrade, wider browser/workflow coverage, accessibility and binary distribution review remain open. Connection tuning does not guarantee a speed advantage over other downloaders.

The previously qualified speed runtime passed **219 checks** (68 Rust, 76 ordinary Python, one
separately enabled >4 GiB resource test and 74 Node), plus native lint, frontend
and installer builds. [Windows CI for this runtime](https://github.com/GeniusDevam/IDMXL/actions/runs/39779365305)
passed. A separate **21.47 GB** pause/process-loss/resume test preserved saved
data and passed independent full-file verification. The matching speed update passed isolated history/migration checks and was installed on the development PC on 24 October 2026. Current 0.2.0 results are recorded separately in [capture/torrent qualification](docs/CAPTURE-TORRENTS.md).

Earlier browser controls were checked in the user's real Chrome session on
extension 0.1.5: Save/Cancel, live progress, Pause/Resume/Cancel and no separate
Chrome download after native handoff. Those observations are retained with their
original runtime rather than counted as new UI tests. See [test evidence](docs/TEST-EVIDENCE.md)
and the [download controls guide](docs/DOWNLOAD-CONTROLS.md) for scope.

## CLI and development

The engine can run independently of the desktop. See the [CLI guide](docs/CLI.md) for queueing, pause/resume, policies, protected input and expired-link replacement.

For the complete fixture suite, install Python 3.11+ and the test dependencies, then run:

```powershell
python -m pip install -r tests/requirements.txt
.\scripts\test.ps1 -Faults -Protocols -Media -MediaBuildDirectory .\.local\media-build
```

Tests use generated data and loopback servers. The separate optional large-file test needs additional disk space; see the test evidence. Test runtimes are not shipped with IDMXL.

| Location | Contents |
| --- | --- |
| `crates/engine` | Transfers, resource validation, checkpoints, queues and publication recovery. |
| `crates/cli` | Command-line interface and browser native host. |
| `apps/desktop` | Tauri/React desktop application. |
| `extensions/edge` | Development browser extension. |
| `scripts` | Build, launch, validation and release helpers. |
| `tests` | Deterministic transfer, recovery, protocol and media fixtures. |
| `docs` | [Feature matrix](docs/FEATURES.md), [architecture](docs/ARCHITECTURE.md), [workflows](docs/WORKFLOWS.md), [plan](docs/PLAN.md) and release evidence. |

## Licensing

A product license for IDMXL's own source has not been selected. Public repository visibility does not designate an open-source license. Third-party components retain their own licenses and notices; see [DEPENDENCIES.md](docs/DEPENDENCIES.md). No rights to Internet Download Manager's code or branding are implied.
