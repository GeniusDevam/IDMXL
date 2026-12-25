# IDMXL audit findings (Fable)

Audit date: 17 November 2026. Auditor: Claude (Fable 5.2 for the source review; Opus 5.5 for research and these reports).
Scope: the **local working tree** of `%USERPROFILE%\Documents\Codex\2026-10-15\i-x20\outputs\IDMXL` on branch `feature/native-capture-torrents`, base `23d4b88`, plus 32 modified tracked files and 16 untracked paths (the 0.3.x/0.4.0 video work). The GitHub branch alone does not contain this code.

This was a read-only audit. I did not build, run, test or benchmark anything, install anything, or change settings. I left the live profile, browser profiles and `D:\IDMXL\source` alone. The only files written are the two reports in `audit/`.

## Corrections and status, 25 December 2026

The findings below were written from source inspection. Building and measuring the fixes showed where they were right, wrong or incomplete.

**Wrong or overstated**
- **Connections.** Everyday downloads were not fixed at four connections. New jobs turned on automatic mode, which *started at one* and needed about four seconds to reach four. That hurt small and medium files more than anything listed here.
- **F1.** Of 22 public download sites that serve ranges, 20 already sent a strong ETag. The ETag-only rule affected two of them (Debian and kernel.org) and all YouTube tracks, not "many CDNs".
- **The October 14 GB runs were not caused by a missing ETag.** That file has a strong one. A cold Cloudflare edge answered the first range probe with `200`, and the engine took that answer as final.
- **F11** was filed as a moderate cost. With 1,000 downloads in the list, one refresh used 812 ms of CPU, every 750 ms.

**Missed**
- Each dropped connection charged the retry allowance of every block in the lease, including blocks never reached. A server that limits each connection could fail a file that was progressing.
- A connection loss of about two seconds failed the job for good.
- One rejected request aborted every healthy response in flight.
- Speed-limited downloads ran a busy loop (9.5 s of CPU in 12.8 s).
- YouTube links are refused before a stated time, and refused or slowed above about 10 MiB per range.
- Raw AAC playlists with a variable bitrate were rejected after a complete download, because the length was guessed from the bitrate.
- The desktop's "parallel requests" box started unticked, and changing the queue's speed limit had no effect while it was running.

**Implemented:** F1 (dates treated as strong under RFC 9110), F2, F3, F4, F5, F6, F7, F8, F9, F11, F14, C2, C4, C6 and X1; part of F10 (one connection fewer, probe during the save dialog), F13, F17. **Open:** F12, F15, F16, C3, C5, C7, X2 to X5, prebuffering during the save dialog, and a matched comparison with IDM.

## How to read this report

Each finding is tagged with its evidence type:

- **[S] Source**: confirmed by reading the cited source lines.
- **[M] Measured**: supported by numbers already recorded in the repository's evidence or reports. I did not re-run anything.
- **[D] Documented**: an external fact from official documentation, standards or upstream code (see [External research](#external-research)).
- **[H] Hypothesis**: plausible from the source or the evidence, but it needs a measurement before anyone acts on its size.

**Priority:** P0 is the largest speed or reliability gap or a release blocker. P1 is high value. P2 is worthwhile. P3 is hygiene. **Confidence** (High / Medium / Low) applies to the claim itself, not to the size of the benefit.

File references are relative to the repository root. Line numbers refer to the working tree on 17 November 2026.

---

## Executive summary

The engine's verified-completion design is careful. It covers identity checks, a bounded writer queue, data flushed before journaling, whole-file SHA-256, no-replace publication, retained validated sessions and persistent cooldowns. The 23 October 14 GB result, where IDMXL took 15.91% less time than IDM, is real but narrow: IDMXL ran **sequentially on one HTTP/2 connection** against a nearly saturated 80 Mbps line.

The largest remaining gaps against IDM are not in the hot ranged loop. They are in **which transfers ever reach that loop**, and in work around it:

1. **Without a strong ETag, a download gets one connection and cannot be resumed** (P0, [S][M]). Weak ETags, Last-Modified-only servers, YouTube/googlevideo and many CDNs fall back to a single sequential request. Pausing or any transport error restarts from byte 0, and durable progress is written only at the very end. The 14 GB comparison ran in this mode. A single dropped connection near the end would have cost about 25 minutes.
2. **YouTube tracks ignore the resolver's own throttling guidance** (P0, [S][D]). yt-dlp marks every YouTube adaptive HTTPS format with `downloader_options.http_chunk_size = 10 MiB` because YouTube throttles larger requests. IDMXL drops that field and fetches the whole track in one sequential request. This matches the slow 28-minute video observed on 14 November.
3. **A single 5xx response fails the whole download** (P0, [S]). Any 500, 502 or 504 on any range request is classed as non-retryable, and the job goes to `failed`.
4. **HLS/DASH segments download strictly one at a time**, each as a full job with its own probe, connections, fsyncs and publication (P0 for segmented media, [S]; size [H]).
5. **One active download per profile** (P1, [S]). IDM runs several downloads at once. IDMXL serializes every job, including batch imports and media components.
6. **The 80-second verification tail on the 14 GB run can be removed** (P1, [S][M]). Sequential mode re-reads the entire file after downloading it. The ranged path already overlaps hashing with the transfer.
7. **Click-to-first-byte latency** (P1, [S][D][H]). IDM documents that it starts downloading while its File Info dialog is open. IDMXL shows its dialog first, then runs two separate probes, starts a worker process and opens new connections. The fair benchmark deliberately disabled IDM's prebuffer, so real use is likely worse for IDMXL than the benchmark suggests.
8. **The desktop costs CPU even when idle** (P1, [S]; size [H]). Every 750 ms the UI reopens the database and rebuilds up to 1,000 job views. Each view decrypts two DPAPI blobs and runs about ten queries.
9. **The updater and torrent registration run PowerShell `-File` without an execution-policy override** (P1 release blocker, [S][D]). On a default Windows 11 client, where the policy is Restricted, update signature checks, installation and `.torrent` association are expected to fail.

Other findings cover tail behavior (no work stealing), HTTP/2 connection policy, storage-flush coupling, torrent checkpoint churn, resolver startup cost and code quality. They are all listed below with their evidence and limits.

---

## 1. Path from click to usable file

This traces the stages a captured browser download passes through. For each stage it lists the code and whether the time spent there is currently measured.

| # | Stage | Code | Measured today? |
|---|---|---|---|
| 1 | Chrome starts its own request. The extension observes `downloads.onCreated`/`onDeterminingFilename` and webRequest headers. Threshold: more than 1,000,000 bytes. | `extensions/edge/capture.js:7`, `:479-501` | No |
| 2 | `sendNativeMessage` starts a new native-host process per message. It reads its config and runs a full `Store::open` (directory canonicalization, two lock files, SQLite open, PRAGMAs). | `crates/cli/src/native_host.rs:108-133`, `crates/engine/src/store.rs:41-193` | No |
| 3 | The location dialog runs **synchronously, before any network work**. | `native_host.rs:63-87`, `:370-377` | No |
| 4 | `prepare_native_capture` makes probe #1, with a new curl easy handle, DNS pinning, TCP+TLS and `Range: 0-0`. | `crates/engine/src/request_context.rs:96-158`, `transport.rs:512-603` | No |
| 5 | Commit. Chrome's download is canceled and erased. `activate_capture` then starts the queue worker, polling for a ready file every 25 ms for up to 5 s. | `native_host.rs:411-433`, `application.rs:176-215` | No |
| 6 | Worker: `Store::open`, scheduler lock, `reconcile`, `next_queued`, then `Engine::run`, which opens a new `Store` in its watcher thread. | `scheduler.rs:25-107` | No |
| 7 | `transfer_file` makes probe #2 on a separate easy handle, so the connection is not reused. | `engine.rs:467-480` | `probe_ms` (443 ms on the 14 GB run) |
| 8 | Body requests on a new `Multi`, with new connections. | `engine.rs:665`, `:709-782` | `request_*_ms` (overlapping sums only) |
| 9 | Transfer: ranged loop (`engine.rs:691-934`) or sequential loop (`:987-1109`). | | `download_ms` |
| 10 | Verification: ranged mode overlaps it with the transfer (`verification.rs`). **Sequential mode re-reads the whole file** (`engine.rs:562-566`). | | `verification_tail_ms` (80,323 ms on 14 GB) |
| 11 | Publication: intent transaction, Zone.Identifier ADS write plus fsync, `MoveFileExW(WRITE_THROUGH)`, completion transaction. | `engine.rs:584-596`, `platform.rs:206-221`, `:318-338` | `publication_ms` (30 ms) |
| 12 | The desktop learns of completion by polling. Notification checks run once a second. | `apps/desktop/src/main.tsx:211`, `src-tauri/src/main.rs:450-506` | No |

**Gap [S]:** Stages 1–6 and 12 are not instrumented. Nobody can currently say how long the time from click to first body byte is, or how it compares with IDM. Add a `capture_timeline` with monotonic timestamps at each stage (see the implementation plan, item 15).

---

## 2. Speed and performance findings

### F1. No strong ETag means one connection and no resume (P0, High; [S][M])

**What the code does**
- A probe is treated as range-capable only when a *strong* ETag is present: `ranged: etag.is_some()` (`crates/engine/src/transport.rs:594-599`). `Headers::etag()` rejects weak tags (`W/"…"`) and missing tags (`transport.rs:31-38`). A server that answers the probe with 200 is sequential (`:565-579`).
- Reuse requires `ranged`. Without it, `reuse == false` and an existing staging file is **deleted** (`engine.rs:490-522`). So every pause, transport error or worker exit on a sequential job restarts from byte 0.
- Sequential jobs persist **no durable progress until the end**. The one checkpoint is written after the body completes (`engine.rs:1095-1105`).
- In sequential mode, writes and SHA-256 hashing run **synchronously inside libcurl's write callback** (`transport.rs:370-387`). They do not use the bounded writer pipeline.
- This is acknowledged as deliberate (`docs/ARCHITECTURE.md:57`, `docs/CLI.md:33`, `docs/PLAN.md:127`, which says "Later exceptions need a documented identity mechanism").

**Evidence [M]**
- `docs/evidence/speed-update.json`: the latest 14 GB IDMXL run was `mode = sequential`, `requests = 1`, `new_connections = 1`, `HTTP/2 = 1`, `callback_write_ms = 66,154`, `callback_hash_ms = 61,870`. The earlier 22 October recovery run on the **same URL** was ranged (921 requests, 841 × 206 and 20 × 429; `docs/RECOVERY-RESULTS.md:44`). The same origin produced different validator behavior on different days. The reason for the sequential choice was not recorded.
- 14 November video handoff: "slow no-ETag sequential delivery" was observed on a YouTube track (`IDMXL-PROGRESS.md:71`).

**Impact**
- Speed: single-connection throughput on any origin that does not send a strong ETag. That covers many file hosts, object stores behind some CDNs, and every googlevideo track.
- Reliability: a long sequential transfer has no recovery. On the 14 GB run the risk window was 25.6 minutes, all lost on any reset.
- UX: Pause is effectively Cancel for these jobs. The UI does not say so (not audited in depth).

**Note:** On the 23 October pair, the single connection reached 69.27 Mbps of a user-stated 80 Mbps line. Multi-connection mode could have added at most about 13% on that path. The bigger gap is the many origins where one connection gets far less than the line rate, plus the reliability exposure. Neither is covered by the current evidence.

**Fix direction:** see implementation plan item 1. Several designs are viable and an experiment is needed. Integrity must stay within the existing invariants: never publish unverified bytes, never mix representations.

### F2. YouTube tracks ignore yt-dlp's 10 MiB chunking hint (P0, High; [S][D])

- `media_pages.rs:193-210` deserializes only `format_id, url, protocol, ext, vcodec, acodec, width, height, fps, abr, language, format_note, has_drm, fragments, language_preference`. It **discards `downloader_options` and the per-format `http_headers`**.
- Upstream yt-dlp sets `CHUNK_SIZE = 10 << 20` and `fmt['downloader_options'] = {'http_chunk_size': CHUNK_SIZE}` on YouTube's plain HTTPS adaptive formats. Its "dashy" variant builds `range=` URL fragments of that size ([yt-dlp `_video.py`](https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/extractor/youtube/_video.py)). A community FAQ states that YouTube throttles requests whose chunk size is above 10 MB ([yt-dlp FAQ mirror](https://codeberg.org/ilapro53/yt-dlp/wiki/FAQ)). yt-dlp's downloader randomizes each chunk to 95–100% of the configured size ([`downloader/http.py`](https://gitea.smoothnet.org/nhyatt/yt-dlp/src/branch/master/yt_dlp/downloader/http.py)).
- Combined with F1, a googlevideo track arrives as one sequential, non-resumable request with UA `IDMXL/0.3.0` (`transport.rs:450`). That is the request pattern YouTube is reported to throttle.
- **[H]** Ignoring `http_headers` (the User-Agent and related headers that match the extraction client) may also cause 403s or slow responses on some formats. Test this before relying on it.

**Impact:** probably the dominant cause of the slow 28-minute YouTube transfer observed on 14 November. That remains a hypothesis until it is measured. It is a P0 for the stated goal of broad YouTube capture.

### F3. One 5xx response fails the whole download (P0, High; [S])

- `Receiver::validate` maps every status outside 2xx/3xx, except 412, 429 and 503, to `http_request_failed` (`transport.rs:125-137`).
- In the ranged loop, `retryable` is true only for transport errors with curl codes 5/6/7/18/28/52/55/56 (`engine.rs:869-872`). Anything else reaches `bail!("{error}")` (`:899`), and `execute_locked` marks the job `failed` (`:436`).
- So one 500, 502 or 504 from a CDN edge, on one of hundreds of range requests, ends the job. Saved extents survive, but the user must retry by hand, and the scheduler moves on to other work. The same applies to 408 and to 5xx responses during the probe.
- The recovery path for 429/503 is careful (persistent cooldown with jittered backoff). The transient-error path is not.

**Impact:** reliability on large and long downloads, and lost time while a job sits failed. IDM's documented "dynamic segmentation" keeps connections busy. IDM's exact retry policy is not documented in what I found, so I am not asserting parity.

### F4. Sequential mode re-reads the file after download (P1, High; [S][M])

- For sequential jobs `verified` is `None`, so `transfer_file` runs `platform::hash_extent(&file, 0, size)`, a full re-read with 64 KiB `read` calls (`engine.rs:562-566`, `platform.rs:188-204`). The callback had already hashed every byte in memory (`transport.rs:381-385`). That digest is stored as the extent digest and then not used for publication.
- [M] 14 GB run: `verification_tail_ms = 80,323` out of 1,617,195 ms total (5.0%). The ranged path's overlapped verifier measured 0.136–2.073 ms on the 399 MB runs (`docs/PERFORMANCE-RESULTS.md:27`).
- **Fix:** run the existing `Verifier` (`verification.rs`) on a second read handle as the sequential prefix grows. This keeps "verified from disk" semantics and removes almost all of the tail. Expected saving on the 14 GB case is about 75–80 s, about 5% of total. That is a direct estimate from the recorded tail.

### F5. HLS/DASH segments download serially, each as a full job (P0 for segmented media, High; size [H])

- `add_media_inner` creates **one component job per unique segment URL** (`media.rs:225-256`). A 1-hour HLS stream with 6-second segments becomes about 600 jobs, with a cap of 20,000 pieces (`:200`).
- `execute_inner` runs components **strictly one after another** through `engine.run_locked` (`media.rs:401-432`). Each component pays for a probe on a new easy handle, a new `Multi` and new connections (the TCP/TLS connections are not reused across components), sequential or ranged transfer, a FULL checkpoint commit, `sync_all`, a Zone.Identifier ADS write plus fsync, `MoveFileExW(WRITE_THROUGH)` and a FULL completion commit (`engine.rs:456-597`). Only one media parent runs at a time (scheduler).
- yt-dlp exposes `-N/--concurrent-fragments` for DASH and native HLS ([man page](https://manpages.debian.org/bookworm/yt-dlp/yt-dlp.1.en.html)). Its default is 1, but users commonly raise it. IDM's segmented-video internals are not documented in the sources I found.
- **[H] size:** if each segment costs one or two RTTs for probing, one TLS handshake and four or five fsyncs, at about 150–500 ms per segment, 600 segments add 1.5–5 minutes of pure overhead with no parallelism. Measure this with a local HLS fixture before relying on the figure.

### F6. Assembly reads and writes the media several times (P1, High; [S])

For a typical two-track YouTube download (each track is one file component), `execute_inner` does the following:
1. Re-hashes every component in full (`media.rs:449-470`), even though each was verified at its own publication.
2. Copies every piece into a new track file with a 64 KiB buffer (`:471-509`), followed by `sync_all`. For single-piece tracks this copy is pure overhead.
3. Runs ffprobe on each track, then an ffmpeg remux (another full read and write), then ffprobe on the output.
4. Runs `sync_all` and re-hashes the output in full (`:563-569`).

Total: roughly 5× reads and 3× writes of the payload, with free space checked at 2× plus 16 MiB (`:440-444`). The copy loop also calls `stopped()`, a SQLite query, every 64 KiB (`:498`). That is about 32,000 queries per 2 GiB.

**Fix:** pass verified single-piece components directly to ffmpeg, keeping them open with deny-write sharing as the code already does. Use ffmpeg's concat demuxer or streamed input for multi-piece tracks. Use the atomic stop flag in tight loops.

### F7. One active download per profile (P1, High; [S])

- `scheduler.rs:12-14` reads "One active job per profile", and the drain loop runs one `engine.run` at a time (`:34-129`). `Engine::run` takes the profile-wide `engine.lock` (`engine.rs:218-230`). `control_download` refuses with `engine_busy` if *any* job is downloading (`application.rs:143-149`).
- IDM's queue and scheduler let several files download at the same time, and manual downloads start independently. The exact defaults were not confirmed from official pages in this audit.
- **Impact:** batch imports of many small or medium files, multi-origin work and media components all serialize. Per-job fixed costs (probe, TLS, worker handoff, fsyncs) are paid one after another and never overlap. For a single large file this does not matter. For "many files" workloads it is probably the largest gap with IDM ([H] magnitude).
- The design reason is valid: a global rate cap and simple ownership. A per-origin connection budget plus a global token bucket can keep both (plan item 6).

### F8. No dynamic segmentation, work stealing or slow-connection replacement (P1, Medium; [S][D])

- Leases are assigned once (`engine.rs:713-743`), sized by `request_span` (`:1167-1180`): 4–128 MiB, shrinking toward the tail. Once all of the file has been assigned, idle slots stay idle while the slowest active lease finishes.
- A stalled connection is only detected through `low_speed_limit(1)` over 30 s (`transport.rs:455-456`), which means less than 1 byte/s for 30 s. A connection that is slow but not stalled is never replaced.
- [D] IDM's official description: "New connection starts downloading file from the half of the largest file segment … keeps all connections busy" ([IDM features](https://cnet.internetdownloadmanager.com/features.html), [IDM segmentation](https://cn.internetdownloadmanager.com/support/segmentation.html)). aria2 offers `--lowest-speed-limit` to drop slow connections and `--min-split-size` to bound splitting ([aria2 manual](https://aria2.github.io/manual/en/html/aria2c.html)).
- **[H]** The size of the effect depends on how uneven per-connection speeds are, for example connections landing on different CDN edges. No current metric measures tail idle time. Add one before choosing a design (plan item 7).
- `docs/PERFORMANCE.md:85-87` already lists "mid-flight speculative work stealing" as not enabled.

### F9. HTTP/2 connection count is uncontrolled and unrecorded (P1, Medium; [S][D][M])

- No code sets `CURLMOPT_PIPELINING`, `CURLOPT_PIPEWAIT` or `CURLMOPT_MAX_HOST_CONNECTIONS` (searched the whole repository).
- [D] Since curl 7.62, multiplexing is on by default, and `PIPEWAIT` defaults to off ([CURLMOPT_PIPELINING](https://www.mankier.com/3/CURLMOPT_PIPELINING), [CURLOPT_PIPEWAIT](https://www.mankier.com/3/CURLOPT_PIPEWAIT)). Handles added before a connection is established tend to open new connections. Handles added after an HTTP/2 connection exists tend to be multiplexed onto it, sharing one TCP congestion window and any per-connection server limit.
- [M] The public 399 MB HTTP/2 runs show `new_connections = 8` for 61 requests (`docs/evidence/performance.json:1242-1248`). So in that timing the eight slots did get eight sockets.
- **[H]** After throttling (admission intervals of 1–30 s, `recovery.rs:104`) or a connection closure, a newly admitted request may multiplex onto an existing connection instead of opening a new one. Concurrency would then collapse silently. The current metrics count *new* connections but not *concurrently open* connections, so this cannot be checked from existing evidence.
- **Fix:** record the peak and time-weighted count of distinct open connections. Then A/B test (a) the default, (b) multiplexing off for range segments and (c) forced HTTP/1.1 across several origins. Leave the default choice open until that is measured (plan item 8).

### F10. Avoidable startup round trips (P1, High for the mechanism; size [H])

- Two probes per captured download: `prepare_native_capture` (`request_context.rs:117-123`) and `transfer_file` (`engine.rs:469-476`). Each runs on its own easy handle outside the body `Multi` (`transport.rs:520-531`), so neither connection is reused. That adds up to about two extra connection setups plus RTTs before the first body byte. On the 14 GB run, `probe_ms` was 443 ms.
- The probe uses `Range: 0-0` and discards the body. "Probe as the first segment", an open-ended `Range: bytes=0-` GET that keeps receiving while the engine decides whether to split, would save a round trip and start payload at once. That matches IDM's documented approach of splitting a running download dynamically.
- [D] IDM "starts to download a file while showing 'Download File Info' dialog" by default ([IDM starting downloads](https://internetdownloadmanager.com/support/using_idm/starting.html)). IDMXL shows the location dialog first (`native_host.rs:370-377`) and fetches nothing until after commit.
- [M] Benchmark consequence: the 23 October method **disabled** that IDM option so IDM got no uncounted prebuffer (`docs/SPEED-RESULTS.md:16`). That is fair for transfer speed, but it understates IDM's advantage in default, user-perceived click-to-file time. The 22 October run, with the option enabled, began IDM's timing at Date Added (`docs/RECOVERY-RESULTS.md:38`). Future benchmarks should report both.
- The worker spawn polls a ready file every 25 ms for up to 5 s (`application.rs:197-210`). The size of this cost is unmeasured.

### F11. Desktop polling cost scales with history (P1, Medium; size [H])

- `main.tsx:211` calls `list_jobs` every 750 ms. Each call runs `Store::open`: `create_dir_all`, canonicalize, a shared maintenance lock, a **blocking exclusive `migration.lock`**, two SQLite connections and PRAGMAs (`store.rs:41-193`). It then runs `Engine::reconcile`, which tries `engine.lock` and, if it gets it, runs an `UPDATE` (`engine.rs:151-162`). Finally it runs `desktop_jobs` (`browser.rs:522-534`).
- `desktop_jobs` → `list` takes up to 1,000 ids and calls `view` for each (`store.rs:423-431`). `view` calls `get`, which runs **`CryptUnprotectData` twice per job** (source URL and resolved URL, `store.rs:368`, `:387-390`) and about ten more queries (policy, settings, cooldown, recovery, request counts, capture phase).
- `watch_application_events` opens the store twice a second and calls `ensure_queue_worker` every second (`main.rs:470-503`).
- The list never needs the decrypted URL: `display_url` is stored in clear (`store.rs:360`), and the origin is in `job_origins`.
- **[H]** The cost of DPAPI per call is unmeasured. If it is on the order of tens of µs, 2,000 calls per 750 ms is a steady few percent of a core. If it is closer to 1 ms, it is most of a core. A micro-benchmark settles this cheaply (plan item 10). Either way, the decryption can be removed from list views.

### F12. Disk flush and checkpoint sit on the only writer thread (P2, Medium; [S][M])

- The storage worker runs `file.sync_all()` (FlushFileBuffers on the whole staging file) and then a FULL SQLite commit, every 32 MiB or 2 s, inline in its single loop (`storage.rs:224-246`, `:364-368`). While it flushes, no queued writes are applied. The 16 MiB queue (`:18`) fills and libcurl pauses (`transport.rs:317-321`).
- [M] `docs/PERFORMANCE-RESULTS.md:29` reports "storage stalls and repeated backpressure callbacks" in diagnostics.
- At 80 Mbps (about 10 MB/s) a 2 s window holds about 20 MB of dirty data, which is harmless. At 1 Gbps it is about 250 MB per flush and would gate throughput. This matters only for faster links or slower disks such as USB or network storage.
- **Fix:** an epoch-based flush on a second thread, using a duplicated handle, so the writer continues while the earlier epoch is flushed. Then commit only extents whose writes finished before the flush began (plan item 11).

### F13. Per-callback allocation and the default 16 KiB receive buffer (P2, Medium; [S][D])

- `Sender::write` copies each callback's data into a fresh `Vec` (`storage.rs:91-97`). `CURLOPT_BUFFERSIZE` is never set (`transport.rs:417-470`), so callbacks arrive in chunks of up to 16 KiB by default ([CURLOPT_BUFFERSIZE](https://curl.se/libcurl/c/CURLOPT_BUFFERSIZE.html); in curl 8.7+ there is one buffer per multi handle).
- At 10 MB/s that is about 640 allocations and channel sends per second, which is trivial. At 1 Gbps it is about 7,600 per second plus channel wakeups. Use a larger buffer (128–512 KiB) and pooled buffers. Measure CPU time before and after.

### F14. Hot-loop SQL polling for stop requests (P2, High; [S])

- `should_stop` queries `SELECT requested …` on every loop iteration (`engine.rs:694`, `:1111-1113`). The loop runs after each `multi.wait` of at most 100 ms, but also on every `continue` when slots are refilled, and every 2 ms while end markers are pending (`:705-708`).
- The scheduler watcher thread calls `store.get` (two DPAPI decrypts) every 100 ms (`scheduler.rs:81-84`). The media monitor runs an aggregate `UPDATE` every 100 ms (`media.rs:361`).
- **Fix:** a shared `AtomicBool` that the watcher thread sets, checked on the hot path, with the database consulted at most every 100–250 ms.

### F15. Resolver startup: hashing 100+ MB and a PyInstaller one-file binary (P2, Medium; [S][D][H])

- Each page resolution SHA-256-hashes `yt-dlp.exe` (up to 32 MiB) and `deno.exe` (up to 128 MiB) before running them (`media_pages.rs:56-82`). Inspection always uses `refresh=true` (`:447`).
- `yt-dlp.exe` is the PyInstaller one-file build. yt-dlp also publishes `yt-dlp_win.zip`, an "unpackaged Windows x64 executable (no auto-update)" built with `--onedir` ([release notes mirror](https://newreleases.io/project/github/bashonly/yt-dlp/release/onedir)). One-file builds unpack to `%TEMP%` on every start, so a one-dir build is likely faster to start **[H]**. I found no published measurement.
- **Fix:** cache a verification receipt keyed on (file id, size, last-write time) while holding a deny-write handle. Evaluate the one-dir build. Measure resolver wall time with each change.

### F16. Per-request blocking DNS for public-only jobs (P3, Medium; [S])

`pin_public` calls `getaddrinfo` synchronously on the engine thread for every new range request (`network.rs:32-46`, `transport.rs:445-447`). The OS cache usually makes this fast. An uncached or slow resolver stalls the whole multi loop. Cache the validated address set per job for a short TTL, re-validating on redirect or on a new origin.

### F17. Small items on the hot path (P3; [S])

- `hash_extent` uses a 64 KiB stack buffer and `try_clone` plus `seek` (`platform.rs:188-204`). The clone shares the file pointer with the original handle. That is safe at today's call sites, but fragile. Use positional reads with 1 MiB buffers.
- The connection count under a speed limit is `connections.min(speed_limit_bytes.min(8))` (`engine.rs:667-671`). This works, but its intent is unclear.
- Dead branch: `download_sequential` checks `error == "server_throttled"` at `engine.rs:1054-1063` after already returning on that error at `:1047-1050`.

---

## 3. Correctness, reliability and recovery

| ID | Finding | Evidence | Priority / Confidence |
|---|---|---|---|
| C1 | Sequential jobs lose all progress on pause, failure or exit (see F1). This is documented as intentional, but users are not told when they pause. | `engine.rs:490-522`; `docs/ARCHITECTURE.md:57` | P0 / High [S] |
| C2 | A transient 5xx fails the job (see F3). | `transport.rs:125-137`; `engine.rs:869-899` | P0 / High [S] |
| C3 | No byte cap without Content-Length. In sequential mode a chunked response with no Content-Length has no upper bound (`limit = headers.length()`, `transport.rs:283`). The free-space check runs only when the total is known (`engine.rs:524-531`). Result: possible disk exhaustion, then `storage_write_failed`. | [S] | P3 / Medium |
| C4 | The 22 October 14 GB failure at 99.91534% (retry budget exhausted under throttling) was fixed by persistent cooldowns. The same class of failure remains for non-429/503 transient errors (C2). | `docs/RECOVERY-RESULTS.md:62` | P1 / High [S][M] |
| C5 | Unclean torrent shutdown forces a full recheck of every confirmed torrent. `service.py:144-152` clears `have_pieces` and calls `force_recheck`. Very large libraries face long rechecks after any crash. This is conservative and correct, but slow. Whether libtorrent 2.x resume data saved with `flush_disk_cache` (`:327`) is already safe enough to avoid this was not established. | [S][H] | P2 / Medium |
| C6 | Torrent resume data is saved every 10 s for **every** job, including paused and completed ones. Each save means a cache flush, DPAPI encryption and a FULL SQLite commit (`service.py:585-588`). libtorrent exposes `need_save_resume_data()` to skip unchanged torrents ([torrent_handle reference](https://libtorrent.org/reference-Torrent_Handle.html)). | [S][D] | P2 / High |
| C7 | The global HTTP speed limit does not cover torrents, and there is no shared bandwidth arbitration between the HTTP queue and libtorrent. The default torrent upload limit is 512 KiB/s (`service.py:28`). In swarms that reward reciprocation, a low upload cap can reduce download speed [H]. | [S][H] | P2 / Medium |
| C8 | The recovery and admission logic is sound: Retry-After dates and seconds, jittered backoff, a separate time budget, per-origin pacing that relaxes only after 64 successes and 2 rejection-free minutes (`recovery.rs:9-16`, `store.rs:744-749`). No defect found. | [S] | — |
| C9 | The publication protocol (intent → ADS → no-replace rename → completion, with identity-checked recovery) is sound (`engine.rs:577-596`, `:1115-1151`). No defect found. | [S] | — |

---

## 4. Security

| ID | Finding | Evidence | Priority / Confidence |
|---|---|---|---|
| X1 | **PowerShell scripts run with `-File` and no execution-policy override.** `verify_authenticode` (`updates.rs:286-305`), the installer launch (`apps/desktop/src-tauri/src/main.rs:351-371`) and the NSIS post-install torrent registration (`installer-hooks.nsh:2`) all use `powershell.exe -NoProfile -NonInteractive -File …`. [D] Microsoft documents **Restricted** as the default execution policy for Windows client computers ([about_Execution_Policies](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_execution_policies)). On a default machine, update verification is expected to fail closed: safe, but updates never install. Torrent association is expected to fail silently. Earlier local qualification probably ran on a machine with a looser policy. | [S][D] | P1 (release blocker) / High |
| X2 | The media resolver's loopback CONNECT proxy has no authentication. Any local process can tunnel to public port 443 while a resolution runs (up to about 95 s) (`media_proxy.rs:21-49`). It already refuses private addresses and other ports. The added risk is low because local processes could connect directly anyway. | [S] | P3 / High |
| X3 | Check-then-run gap on verified helper binaries: the hash is checked by path and the binary is then started by path (`media_pages.rs:56-85`; `media_helper.rs` `paths()`). Exploiting it needs same-user write access, which already defeats the threat model. Holding a deny-write handle across launch closes the gap cheaply and also enables the F15 cache. | [S] | P3 / High |
| X4 | Torrent URL fetch from the desktop path uses Python `urllib` with no public-address check (`service.py:90-96`). The browser path correctly goes through `small_http` with pinning (`torrent.rs:97-101`). The desktop path is user-typed, so the SSRF risk is low. | [S] | P3 / Medium |
| X5 | Proxies are disabled everywhere: `easy.proxy("")` (`transport.rs:449`, `small_http.rs` fetch). Corporate users behind a mandatory proxy cannot download at all. This is presumably deliberate for public-only pinning, but it is a compatibility gap. | [S] | P2 / High |
| X6 | Positive: native-host origin pinning and a 256 KiB frame cap (`native_host.rs:9`, `:120-125`); request-context header allow-list and same-origin-only replay (`request_context.rs:19-65`); DNS pinning revalidated per request and redirect (`network.rs:50-88`); ed25519 manifests with sequence, freshness and anti-equivocation (`updates.rs:91-159`); job objects with kill-on-close and memory caps for helpers. No defects found in these. | [S] | — |

---

## 5. Code quality, resource use and maintainability

- **Store reopened everywhere [S].** Desktop commands, the watcher, native-host requests, scheduler watcher threads and media monitors each call `Store::open`, which takes a *blocking* exclusive `migration.lock` and opens two connections (`store.rs:41-58`). A long-lived store per process, behind a mutex, would cut lock churn. P2.
- **N+1 view construction [S].** `view`/`get` run about ten queries and two decrypts per job (`store.rs:359-422`). The list could be one joined query. P2.
- **Dual IPC framings [S].** The Chrome native host uses native-endian length prefixes (`native_host.rs:99`, `:523`). The torrent RPC uses little-endian (`torrent.rs:43-47`). Both are correct on x64. Note it only for future ports.
- **Error-code allow-lists duplicated** in `engine.rs:377-417` and `native_host.rs:472-513`. New codes silently become `transfer_failed` or `handoff_rejected`. P3.
- **Settings stored as stringly-typed rows** (`settings` table with `adaptive:{id}`, `retry_override:{id}`, `file_deleted:{id}`) grow without bound and are read in hot paths (`store.rs:369`, `:412`, `:620`). P3.
- **Packaging hygiene [S].** `tauri.conf.json` bundles the whole `extensions/edge/` directory, including `*.test.cjs` and `package.json`, into the installer. P3.
- **Docs drift [S].** `docs/PERFORMANCE.md` describes the pipeline well but does not mention that sequential mode bypasses it (callback-thread writes and hashing). `IDMXL-PROGRESS.md:28` states the ranged guarantees without that caveat. P3.

---

## 6. Usability

- **Pause semantics are hidden** (C1). The UI should state when a download cannot resume, before the user pauses. (I recall from general familiarity that IDM shows a "Resume capability" field in its download dialog. I did not verify this in this audit.)
- **Location dialog before transfer** (F10). Users wait for the dialog *and then* for setup. IDM prebuffers during its dialog by default.
- **Single active job** (F7). Users adding several files see all but one queued.
- **Video:** 95 s resolver timeout, a five-minute selection cache and two-track limits are reasonable. The quality list is bounded to 100 video and 100 audio entries (`media_pages.rs:358`).
- **Accessibility:** not assessed beyond noting that the desktop job list re-renders every 750 ms without virtualization (`main.tsx:685`). That can disturb screen readers and costs render time with long histories ([H]).

---

## 7. Tests and evidence coverage

**Present [S]:** Rust unit tests in each module; Python fixtures for transfers, recovery, protocols (TLS/HTTP2), resources (>4 GiB), media and torrents; Node tests for every extension module (`scripts/test.ps1:45` now globs `extensions/edge/*.test.cjs`); and a Windows CI workflow (`.github/workflows/windows.yml`) covering faults, protocols, media and torrents plus desktop clippy and fmt.

**Gaps:**
1. **No performance gate in CI.** Benchmarks are manual (`scripts/benchmark-performance.py`). A regression in request count, tail time or CPU would not be caught. P1.
2. **No fixture for transient 5xx mid-range** (C2), **validator-less resume**, **an HTTP/2 multiplex collapse**, **slow-but-alive connections**, or a **content change mid-download on a validator-less server**. P1.
3. **No click-to-first-byte or click-to-file timing**, for either IDMXL or IDM. P1.
4. **No HLS/DASH throughput fixture with many segments**, only correctness fixtures. P1.
5. **No clean-machine (Restricted execution policy) update test** (X1). P1.
6. The browser video scenarios mock native replies (`IDMXL-PROGRESS.md:69`). The real two-track YouTube end-to-end test did not finish within 5 minutes (`:71`).
7. Not re-run for this audit: I did not execute any tests. The current dirty tree's test status is as last reported (75 Rust, 86 extension and eight Chromium scenarios on 14 November, `IDMXL-PROGRESS.md:71`).

---

## 8. IDMXL versus IDM: measured record with conditions

These rows are reproduced from the repository's reports, with their conditions and failures. They cannot be pooled into one claim.

| Date / build | Workload | IDM | IDMXL | Conditions and caveats |
|---|---|---|---|---|
| 21 Oct, earlier 4-connection build | Blender 4.5.9 ZIP, 399,051,129 B, 3 runs each | 54.3 s mean | 58.9 s mean (8.6% slower) | Verified checksums. See `../IDMXL-IDM-Comparison-2026-10-21/` |
| 21 Oct, optimized build, 8-request configuration | Same ZIP; order IDM, X, X, IDM, IDM, X | 55.572 s mean (49.464–63.045) | 48.245 s mean (47.673–48.583), 13.19% less | IDM saved setting 8 connections. Timing ran from command launch to full file plus exclusive read (IDM) or process exit (IDMXL), polled every 100 ms. External hash excluded. IDMXL includes built-in verification. CPU, memory and sockets not measured. 61 body requests versus 381 on the old engine. Over HTTP/2: 8 new connections (`docs/PERFORMANCE-RESULTS.md:12-29`) |
| 21 Oct, 8-connection ceiling | Tears of Steel DCP ZIP, 14,004,054,153 B | 33m 35s, completed | **Failed at 99.91534%** | Retry budget exhausted under throttling. An interrupted IDM attempt was excluded (`../IDMXL-Large-File-Tests-2026-10-21/`) |
| 22 Oct, recovery build `eb087af`, 4-connection ceiling | Same 14 GB ZIP; order IDM, then IDMXL | 29m 22.3s (63.57 Mbps). Option "start while File Info shown" **enabled**; timing from Date Added | 62m 43.2s (29.77 Mbps). Ranged: 921 requests, 20 × 429; about 12m 06s saved-block revalidation; about 20m 22s cooldowns | Two background IDM CLI handoffs excluded. IDM destination corrected mid-run through its chooser (counted in timing). Both SHA-256 and all ZIP CRCs passed (`docs/RECOVERY-RESULTS.md`) |
| 22 Oct, speed candidate, first run | Same 14 GB ZIP | — | 29m 56.5s (62.36 Mbps), sequential, 1 HTTP/2 request | IDM setup interrupted that day; no valid IDM result. Logs preserved (`docs/SPEED-RESULTS.md:50`) |
| 23 Oct, frozen `0bfe65c`, 4-connection ceiling | Same 14 GB ZIP; order IDM, then IDMXL | 32m 03.4s (58.25 Mbps). Option "start while File Info shown" **disabled** for the test; 4 receiving rows observed | 26m 57.3s (69.27 Mbps), 15.91% less; **sequential**, 1 request, `verification_tail_ms` 80,323 | Polling up to about 0.5 s; one-second UI timestamp precision. External SHA-256 and ZIP CRC checks outside timing. 5% tolerance declared before testing. One fixed-order pair (`docs/SPEED-RESULTS.md`) |
| Controlled loopback | 1 GiB + 257 B, 3 tail rejections, 1 connection, 4 MiB leases | — | 84.204 s → 63.779 s mean (24.26% less) | Mechanism test for retained validation only. Order old, new, new, old. An interrupted first attempt was excluded |
| Controlled loopback | 20 GiB + 257 B, pause at 5 GiB, kill at 10 GiB | — | Verified; 10,854,858,752 bytes reused | Correctness, not speed |
| Environment failures retained | Default sandbox blocked loopback; default-temp publication access failure | — | — | Both resolved with authorized networking and an owned temp folder (`docs/SPEED-RESULTS.md:60`) |

**Interpretation [M]:** On the 23 October pair, both apps were mostly limited by the path. IDMXL's single connection nearly filled the stated line rate, while IDM's four connections reached less on that run. Nothing in the record measures:
- multiple origins, especially validator-less or HTTP/2 multiplexing CDNs;
- many-file batches;
- segmented video;
- click-to-file time with IDM's default prebuffer;
- CPU and memory;
- behavior under transient 5xx errors.

Those are where the source points to the largest gaps.

---

## 9. Promising ideas that need evidence

1. **Last-Modified plus size identity for range mode** (F1). Safety depends on how often servers change content without changing Last-Modified or size. Needs a fault fixture and a survey of real origins.
2. **Chunked sequential mode** (F1, F2). Fetch `Range: bytes=N-(N+chunk)` sequentially with per-chunk Content-Range validation. This gives resumability and avoids YouTube throttling without parallelism. It could be the safest first step.
3. **googlevideo-specific identity** using the URL's `clen` and `lmt` parameters. **[H]** That these parameters stay stable is my inference; I did not verify it in primary sources.
4. **HTTP/3 (QUIC).** A Habr article attributes slower yt-dlp downloads to HTTP/2 versus the HTTP/3 browsers use ([habr.com/en/articles/831846](https://habr.com/en/articles/831846)). This is community evidence only. Treat it as a lead, not a finding. It would need curl built with an HTTP/3 backend; `docs/PERFORMANCE.md:85` already lists it as not enabled.
5. **Probe as first segment** (F10).
6. **Background flush epochs** (F12).
7. **Learned per-origin connection policy.** Persist the best concurrency and protocol per origin (already noted as future work, `docs/PERFORMANCE.md:85`).
8. **Torrent recheck avoidance** (C5).

---

## 10. Areas not assessed, or only partly assessed

- **Not read in full:** `apps/desktop/src/main.tsx` (rendering, accessibility), `torrents.tsx`, `workflows.tsx`, `controls.tsx`; `crates/engine/src/{browser,capture,management,workflows,performance,model}.rs`; `extensions/edge/{capture,browser-bridge,downloads-panel,media-*}.js` beyond the targeted lines; `tests/*.py` bodies. Findings in these areas are limited to the lines cited.
- **Not run:** every number in this report comes from existing repository evidence or from the code. The DPAPI cost, resolver startup cost, HLS per-segment overhead and HTTP/2 collapse are open hypotheses.
- **IDM internals:** not inspected. IDM behavior cited here comes only from IDM's own public pages.
- **Release:** the SBOM and licence notices, the signing-key process and `scripts/sign-release.py` were not reviewed in depth. Browser-store distribution was out of scope.
- **Power loss, disk-full, non-NTFS or network storage, sleep and network transitions:** reviewed only where the code touches them (flush ordering and publication). Not qualified.
- **The extension version actually loaded in the user's browser:** not checked, by instruction.

---

## External research

### Web search: useful

Web search changed several findings. The sources that mattered:

| Source | What it established | What it changed |
|---|---|---|
| [yt-dlp YouTube extractor source (`_video.py`)](https://github.com/yt-dlp/yt-dlp/blob/master/yt_dlp/extractor/youtube/_video.py) | `CHUNK_SIZE = 10 << 20`; plain HTTPS adaptive formats get `downloader_options = {'http_chunk_size': CHUNK_SIZE}`; the "dashy" variant builds `range=` fragments of that size | Turned the YouTube slowness lead into **F2** (P0). Defined plan items 1 and 2 (chunked range fetch and honoring resolver hints) |
| [yt-dlp FAQ (community mirror)](https://codeberg.org/ilapro53/yt-dlp/wiki/FAQ); [yt-dlp HTTP downloader](https://gitea.smoothnet.org/nhyatt/yt-dlp/src/branch/master/yt_dlp/downloader/http.py) | "YouTube throttles any request with an http chunk size of > 10MB"; chunk size randomized to 95–100% | Supports F2. The randomization detail went into the plan. Community claim, cross-checked against the upstream constant |
| [IDM: Dynamic Segmentation and Performance](https://cn.internetdownloadmanager.com/support/segmentation.html); [IDM features](https://cnet.internetdownloadmanager.com/features.html) | Documented IDM behavior: segments split dynamically during the download; a new connection takes the back half of the largest segment; connections reused without a new connect or login | Basis for **F8** and the work-stealing design (plan item 7). The exact algorithm is undocumented, so it is not assumed |
| [IDM: Downloading files, File Info dialog](https://internetdownloadmanager.com/support/using_idm/starting.html) | Documented: IDM "starts to download a file while showing 'Download File Info' dialog" | Basis for **F10** (prebuffer during the location dialog) and the benchmark recommendation to measure default click-to-file time as well as transfer time |
| [IDM Options dialog](https://www.internetdownloadmanager.com/support/using_idm/options.html); [IDM speed FAQ](https://www.internetdownloadmanager.com/register/new_faq/functions8.html) | IDM's own guidance conflicts: about 4–8 connections in one place, 16–32 for broadband in another; per-server exceptions exist | Informed the benchmark matrix: test both default and matched connection counts, and record IDM's per-server exceptions |
| [CURLMOPT_PIPELINING](https://www.mankier.com/3/CURLMOPT_PIPELINING); [CURLOPT_PIPEWAIT](https://www.mankier.com/3/CURLOPT_PIPEWAIT); [curl-library thread, Oct 2024](https://curl.se/mail/lib-2024-10/0013.html) | Multiplexing on by default since 7.62; PIPEWAIT off by default | Basis for **F9**. Changed it from "probably collapsed" to "timing-dependent". The repository's own evidence shows 8 connections in one run |
| [CURLOPT_BUFFERSIZE](https://curl.se/libcurl/c/CURLOPT_BUFFERSIZE.html) | 16 KiB default, 10 MB maximum since 7.88; one buffer per multi handle since 8.7 | Basis for **F13** |
| [aria2c manual](https://aria2.github.io/manual/en/html/aria2c.html) | `--lowest-speed-limit`, `--min-split-size` (2× rule), piece selectors | Comparable-tool design reference for F8 and plan item 7 (slow-connection replacement, minimum split size) |
| [Microsoft: about_Execution_Policies](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_execution_policies) | Restricted is the default on Windows clients | Raised **X1** to a release blocker |
| [libtorrent torrent_handle reference](https://libtorrent.org/reference-Torrent_Handle.html) | `need_save_resume_data()` exists | Basis for **C6** |
| [yt-dlp onedir release asset](https://newreleases.io/project/github/bashonly/yt-dlp/release/onedir) | `yt-dlp_win.zip` is an unpackaged one-dir Windows build | Basis for **F15**. The startup gain is not measured anywhere I found, so it stays [H] |
| [yt-dlp man page](https://manpages.debian.org/bookworm/yt-dlp/yt-dlp.1.en.html) | `-N/--concurrent-fragments` applies to DASH and native HLS (default 1) | Supports the parallel-segment design in plan item 5 |
| RFC 9110 conditional requests (secondary sources: [MDN](https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/Conditional%5Frequests), [RFC 7232](https://datatracker.ietf.org/doc/rfc7232/)) | If-Range with an entity tag needs strong comparison. A date validator must be strong; Last-Modified has one-second resolution | Shaped the safety limits in plan item 1. **The search did not return RFC 9110's normative text.** Implementers must read RFC 9110 §8.8.2 and §13.1.5 directly |
| [Habr: yt-dlp and HTTP/3](https://habr.com/en/articles/831846) | Community claim that HTTP/3 is faster for YouTube | Recorded only as an idea needing evidence (§9.4). Not used in any finding |

No benchmark with a transparent method comparing IDM with other download managers turned up. The comparison pages and videos I found do not disclose file, origin, connection settings or repetitions.

### YouTube: partly useful

- **Useful:** [Mastering libcurl (2/2), Daniel Stenberg, 2023-11-20](https://www.youtube.com/watch?v=9KqnXsSxqGA). Its chapters pointed to the exact libcurl features this audit then checked against curl's official docs:
  - [25:24 Downloads: buffer size](https://www.youtube.com/watch?v=9KqnXsSxqGA&t=1524s) → F13 (`CURLOPT_BUFFERSIZE`)
  - [34:50 multiplexing](https://www.youtube.com/watch?v=9KqnXsSxqGA&t=2090s) → F9 (PIPEWAIT and connection policy)
  - [43:04 stop slow transfers](https://www.youtube.com/watch?v=9KqnXsSxqGA&t=2584s) → F8 (slow-connection replacement instead of the 1 B/s for 30 s stall rule)
  - [23:21 resume and ranges](https://www.youtube.com/watch?v=9KqnXsSxqGA&t=1401s) and [1:53:04 conditionals](https://www.youtube.com/watch?v=9KqnXsSxqGA&t=6784s) → plan item 1
  - [1:09:27 share API](https://www.youtube.com/watch?v=9KqnXsSxqGA&t=4167s) → plan item 9 (reusing the probe's DNS, TLS session and connection for body requests)
  
  I did not watch the talk in full. The technical claims were checked against curl's documentation pages, not taken from the video.
- **Not useful:** IDM-versus-others speed videos such as [IDM vs FDM vs ABDM (2025)](https://www.youtube.com/watch?v=FYRJijALmzQ) (147 s, no file, origin, connection settings or repetition disclosed). They are not usable as evidence and changed nothing.
- I found no engineering talk specifically about IDM, or a measured talk on segmented-download acceleration. The YouTube page bodies were not readable through the fetch tool, so video metadata and chapters were read in the in-app browser.

### Privacy

No repository contents, credentials, paths, logs or user identifiers were sent in any search or fetch. Queries used only public product, protocol and library terms.
