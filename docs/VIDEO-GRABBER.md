# Browser video grabber — 0.3.0

8 November 2026. The video grabber adds automatic discovery and an on-video entry point to IDMXL's existing native media engine.

## Use it

1. Build the app with `scripts/build.ps1 -VideoPages` for video-page lookup, then reload **IDMXL — Downloads** (extension 0.4.0) on the browser's extensions page.
2. In its popup, click **Enable video detection**. If website access is needed, IDMXL opens a setup tab. Click **Allow access and enable** there and approve Chrome's prompt. This switch is separate from ordinary download capture.
3. Reload the video page and start playback. Click **Download video with IDMXL**, or choose **Videos in this tab** in the extension popup.
4. Select a detected source, its original video quality, matching audio language and container. The highest listed resolution is selected initially. Direct files default to their existing container where supported; manifests and unknown containers default to Matroska for broad stream-copy compatibility.
5. Click **Choose location & download**. Confirm the filename and folder in IDMXL's native Save dialog. Cancel or closing that dialog adds no media job.

On YouTube, the picker looks up the watch page to list the site's original video and audio tracks. On other HTTPS websites, **Videos in this tab** can look up the page when the player exposes no supported source. The lookup uses pinned yt-dlp and Deno tools. IDMXL downloads and assembles the supported tracks itself. Each track is requested the way its site expects: the resolver's request headers, its largest accepted range and its earliest valid time are kept with the job. YouTube refuses or slows requests that ignore them. Site changes, login requirements, DRM, live streams, and unsupported track protocols can limit what appears.

After confirmation, IDMXL opens and starts its download queue. The video joins that queue; existing queue hours, limits and active jobs still apply. Progress and Pause/Resume/Cancel are available in IDMXL and the extension. No Chrome file download is created by this video action. Watching the original video in the browser can still use bandwidth independently.

There is no extra capture-receipt popup. The quality picker is the deliberate selection/confirmation interface. Closing it before clicking Download does not start anything. During a native Save dialog, cancel using that dialog.

## Detection and limits

- Detects direct HTTP(S) video/audio elements and supported media responses, including cross-origin embedded frames where site permissions allow access.
- Detects HLS/DASH responses by MIME type even when URLs have no `.m3u8`/`.mpd` suffix. Blob/MSE players can work when their backing supported manifest is observable. A standalone blob/data URL is not a downloadable source.
- Deduplicates repeated requests; excludes recognized segment/subtitle/key files. Keeps at most 24 candidates per tab and 40 tabs, prioritizing manifests when full. Candidates expire after 30 minutes and clear on navigation, tab closure, disable or browser restart. URLs remain in extension session memory, not local persistent storage. Query tokens are omitted from displayed source labels.
- Detection only identifies candidates. The engine validates the selected source and format. It still enforces public-address/redirect checks, bounded manifests, exact quality selection, protected local state, source hashes, no overwrite and verified stream-copy assembly.
- Supports the clear, finished HLS and static DASH subsets in [MEDIA.md](MEDIA.md) and direct HTTPS tracks returned by the page resolver. Encrypted/DRM media, live streams, sources needing browser cookies/headers, playlists/batches, and arbitrary single-use stream requests are outside this release.
- Multiple videos/ads in one frame may produce several candidates; select the intended source. The overlay follows the most recently active video in that frame. Use the extension popup for audio-only pages or native video fullscreen where an overlay cannot be displayed.
- Compatible containers preserve source quality; they do not convert codecs. MP4 does not accept every WebM/Matroska codec. Select the original container or MKV when appropriate. Source expiry requires playing the video again and rediscovering it; it does not silently refresh a changed media plan.

## Implementation and verification

Content scripts run in the isolated extension world and do not intercept player code. Web pages have no message bridge to native commands. The content script can report candidates/counts and open a trusted extension page; only that page submits bounded native media requests after user selection.

Native protocol version 8 adds a parser hint, quality dimensions/audio groups and durable activation. The hint selects the existing parser, never bypasses it. The prior protocol remains compatible. Successful media activation is journaled: repeating a lost acknowledgement cannot resume a later manual pause. An audio-only HLS group selection bug was also corrected.

Verification for this change includes:

- Rust engine/protocol tests, including queue activation and duplicate acknowledgement after pause.
- Extension tests covering cold-worker observation, MIME classification, deduplication, bounded retention, navigation/expiry, iframe document scope, private-window exclusion, permissions/off control, trusted message boundaries and quality/audio matching.
- Real generated-media transfers checking original 8K video/audio, HLS/DASH assembly, extensionless master/rendition addressing, audio packet preservation, invalid manifest hints and pause/restart.
- An isolated Chromium test with a generated playable WebM: visible overlay, trusted picker, quality/audio matching, simulated native Save cancellation/retry, no Chrome download, blob-backed manifest discovery, iframe detection and off switch. Native replies in this UI test are controlled fixtures; real native framing/network validation and real media transfers are tested separately.

Run the regular suite with `scripts/test.ps1 -Faults -Protocols -Media -Torrents`. The optional `node tests/browser-media.mjs` uses a separate Chromium profile and an installed Playwright module; its header documents the two environment settings. Screenshots/results go under ignored `.test-output/` and are not shipped.

Page lookup runs the separately staged upstream utilities with browser cookies, plugins and remote add-ons disabled. HTTPS requests pass through a local broker that resolves and pins public addresses. The most recent page results are kept in protected local storage for up to five minutes of reuse when adding a job. The resolver's versions and hashes are in `scripts/stage-video.ps1`. Public installers currently carry the direct and manifest grabber. Local builds can stage the page tools with `-VideoPages`.
