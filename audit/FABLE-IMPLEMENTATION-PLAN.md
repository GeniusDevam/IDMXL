# IDMXL implementation plan (from the Fable audit)

This plan is for the agents who will implement and test the changes. It is based on [`FABLE-FINDINGS.md`](FABLE-FINDINGS.md); the finding IDs (F1, C2, X1, …) refer to that report. Nothing in this plan has been built or measured yet. Where the evidence does not settle a design, the options and the experiment that decides between them are listed, and the choice is left open.

## 0. Ground rules for every item

**Working copy**
- Work in `%USERPROFILE%\Documents\Codex\2026-10-15\i-x20\outputs\IDMXL`. The current video work exists only in the local working tree: 32 modified tracked files and 16 untracked paths. Commit or branch it before starting, so that no item is built on a partial tree.
- `D:\IDMXL\source` is a backup. Never modify it. Follow `AGENTS.md`, which says to keep `.trail/`, `.codex/` and the local instructions untracked.

**Invariants no change may weaken**
- Never publish bytes that have not been verified from disk.
- Never mix two representations of a resource in one file.
- No-replace publication, with identity-checked recovery.
- Public-address and redirect checks for browser-initiated jobs.
- Same-origin-only replay of request context, with DPAPI at rest.
- Bounded buffers.
- Respect Retry-After and server throttling.
- Durable extents only after the data has been flushed.

**Delivery and rollback**
- Every behavior change ships behind a **setting or feature flag**, default off, until it meets its acceptance criteria. Keep the old path for at least one release so it can be rolled back.
- Schema changes must be additive. Use the existing pattern: a versioned migration plus a `VACUUM INTO` backup of the previous schema (`crates/engine/src/store.rs:84-182`). Bump `SCHEMA_VERSION` once per release, not once per item.

**Instrumentation and testing**
- **Instrument before optimizing.** Item 15's metrics land first, because several items depend on them to judge results.
- Each item adds the fixtures listed in its section. Run them with `scripts/test.ps1` and in CI.
- Benchmarks follow the shared protocol in §3. Keep failed and interrupted runs, labeled, in the evidence.

---

## 1. Ranked recommendations

Impact is the expected effect on the owner's top priority, fast and verified completion, and on reliability. Effort is engineering time. Risk is the chance of breaking an invariant or causing a regression.

| Rank | Item | Findings | Impact | Effort | Risk | Depends on |
|---:|---|---|---|---|---|---|
| 1 | Resumable, multi-connection transfers without strong ETags | F1, C1 | **Very high** (speed and reliability across many origins) | M–L | **Medium–High** (integrity) | 15 |
| 2 | Honor the resolver's YouTube hints (10 MiB chunks, headers) | F2 | **Very high** for YouTube | S–M | Medium | 1 (design A minimum) |
| 3 | Retry transient HTTP errors per range | F3, C2, C4 | High (reliability, fewer stuck jobs) | S | Low | — |
| 4 | Overlapped verification in sequential mode | F4 | Medium (about 5% on 14 GB sequential) | S | Low | — |
| 5 | Parallel segment fetching and lighter assembly for HLS/DASH | F5, F6 | **Very high** for segmented media | M | Medium | 3; 15 |
| 6 | Concurrent downloads with per-origin and global budgets | F7 | High for multi-file work | L | Medium–High | 3, 11, 15 |
| 7 | Dynamic segmentation (work stealing) and slow-connection replacement | F8 | Medium–High (tail time) | M | Medium | 15 |
| 8 | Explicit HTTP/2 and connection policy, by experiment | F9 | Medium (origin-dependent) | S | Low | 15 |
| 9 | Startup latency: one probe, probe as first segment, prebuffer during the dialog | F10 | Medium–High (perceived speed) | M | Medium | 1, 15 |
| 10 | Desktop polling cost: long-lived store, list without decryption | F11, §5 | Medium (CPU and battery) | S–M | Low | — |
| 11 | Storage path: flush epochs, larger curl buffer, pooled buffers | F12, F13, F14, F17 | Low at 80 Mbps; High at 1 Gbps | M | Medium | 15 |
| 12 | Updater and installer without PowerShell execution-policy dependence | X1 | **Release blocker** | S–M | Low | — |
| 13 | Torrent checkpoint churn, recheck policy, bandwidth arbitration | C5, C6, C7 | Low–Medium | S–M | Low–Medium | — |
| 14 | Resolver startup latency | F15, X3 | Low–Medium (video inspection) | S | Low | — |
| 15 | Observability and a performance gate in CI | §1 table, §7 | Enabler for every item | S–M | Low | — |
| 16 | Hygiene: dead code, packaging, error-code registry, docs, proxy option | F16, F17, X2, X4, X5, §5 | Low | S | Low | — |

## 2. Sequence

**Phase A, measurement first.** Roughly 1–2 agents in parallel.
- Item 15 (metrics and fixtures).
- Item 12 (release blocker, independent).
- Item 3 (small and safe).
- Item 4 (small and safe).
- Item 10 (independent).

**Phase B, the largest speed gaps.**
- Item 1, design A, then item 2.
- Item 5, in parallel with item 1, because the two touch different code: the `media.rs` executor versus the `transport`/`engine` identity path.
- Item 8: run the experiment as soon as item 15's connection metrics exist.

**Phase C, scheduling and tail.**
- Item 7, after item 15's tail metric shows whether it is worthwhile.
- Item 9.
- Item 6. This is the largest change, so do it after items 3 and 11 have stabilized the single-job path.

**Phase D, polish.** Items 11, 13, 14 and 16.

**Matched IDM comparison.** Run it at the end of Phase B and again at the end of Phase C, using §3. Do not make a superiority claim before then.

Items that can run in separate sessions without touching the same files:
- 12 (`updates.rs`, `installer-hooks.nsh`, `src-tauri/src/main.rs`)
- 10 (`apps/desktop/*`, `store.rs` list functions only)
- 13 (`torrent/service.py`)
- 14 (`media_pages.rs`)

Items 1, 3, 4, 7, 8, 9 and 11 all touch `engine.rs` and `transport.rs`. Do them one at a time, or coordinate the branches.

---

## 3. Shared validation protocol

### 3.1 Correctness gates (every item)

1. `cargo fmt --check`, warnings-denied clippy (root and desktop), and `scripts/test.ps1 -Faults -Protocols -Media -Torrents` all pass.
2. The new fixtures for the item pass, including fault injection at each persistence barrier the item touches (the `fault::point` names in `engine.rs`, `storage.rs` and `store.rs`).
3. Every completed output is checked against an independently computed SHA-256 of the source fixture.
4. Resume after **process kill** at least at these points: 10%, 50%, after the final byte but before publication, and after rename but before the completion commit. Each must resume without refetching durable blocks, or must refetch only when identity has changed. Keep the existing 20 GiB+257 kill/resume case passing for ranged mode.
5. **Changed content must be detected** (critical for items 1 and 2). The fixture server swaps the file mid-download in each way that matters:
   - same size and same Last-Modified (adversarial);
   - same size, new Last-Modified;
   - new size.

   The job must never publish a mixed file. Record which cases are detected before publication and which only at verification. Same size with the same Last-Modified can only be caught when a trusted hash exists. That limit must be documented and accepted explicitly; see item 1.

### 3.2 Performance protocol for internet comparisons

**Fixed conditions to record for every run**
- Machine: CPU, RAM, Windows build, power plan, AC power.
- Disk: destination volume, its free space and file system.
- IDMXL: binary SHA-256, settings and flags.
- IDM: version and the full settings snapshot (maximum connections, per-server exceptions, "Start downloading immediately while displaying Download File Info" on or off, temp folder volume, speed limiter).
- Run context: time of day, and that no other transfer is running.

**Link calibration** immediately before each pair: a 30 s reference download from a neutral CDN with `curl.exe`, reporting Mbps. Discard a pair if calibration drops more than 20% between its two halves.

**Ordering:** ABBA, or randomized pairs. At least **5 pairs** per cell for internet tests and at least 3 for loopback. Report every sample, the median and the IQR. Never pool different builds or settings.

**Timing points.** Report both:
- *Click-to-usable-file*: from the user action (or command launch) to a verified, published file. For IDM, the full-size file readable with an exclusive handle.
- *Transfer-only*: from the first body byte to the final byte.

Also record IDMXL's per-stage capture timeline from item 15.

**Two configuration columns**
- *Defaults*: each app as installed, including IDM's prebuffer setting at its default.
- *Matched*: equal connection ceilings of 4 and 8, with IDM's prebuffer disabled.

**Resource metrics:** process CPU time (all IDMXL processes), peak working set, bytes written to disk (ETW or `Get-Counter`), requests, distinct connections and failures.

**Workload matrix**

| ID | Workload | Why |
|---|---|---|
| W1 | Large file of 4 GB or more from **3 or more origins**: (a) a CDN with strong ETag; (b) an origin with no ETag or only a weak one, but with Last-Modified and range support; (c) an HTTP/2 CDN | F1, F8, F9. The 23 October pair covered one origin only |
| W2 | 50–500 MB files, same origins | Startup share of total time |
| W3 | A batch of 100 files of 1–5 MB from 2 origins | F7, F10 |
| W4 | HLS VOD with 300 or more segments, and static DASH (public test streams, for example DASH-IF test vectors or Apple's sample HLS) | F5, F6 |
| W5 | YouTube two-track (video plus audio) at 1080p, 10–30 minutes, against IDM's video capture where available | F2 |
| W6 | Loopback faults: 429 and 503 with Retry-After; 500/502/504 bursts; a connection reset every N MiB; one connection throttled to 10% speed; a server with no ETag; content changed mid-download | F3, F7, F8, item 1 safety |
| W7 | Process kill, sleep and resume, network switch (Wi-Fi to Ethernet) during W1(b) | Recovery |
| W8 | Idle desktop with 1,000-job history, 10 minutes | F11 |

**Pre-declared acceptance band:** keep the existing 5% practical tolerance. Claim "IDMXL is at least as fast as IDM" for a workload only when the IDMXL median is no higher than the IDM median plus 5% across at least 2 of 3 origins, with zero integrity failures. Report losses as clearly as wins.

### 3.3 Performance gate in CI (loopback, item 15)

Run `scripts/benchmark-performance.py`-style paired loopback cases against the previous release binary. Fail the build if any of these regress beyond a recorded threshold: request count, median wall time (more than 10% on unshaped cases), verification tail, CPU time or peak queue size.

---

## 4. Items in detail

### Item 1: resumable, multi-connection transfers without strong ETags (F1, C1)

**Problem.** Range mode and resume require a strong ETag (`transport.rs:594-599`, `engine.rs:490-522`). Otherwise there is one connection and restarts begin at byte 0. Durable progress is written only at the end (`engine.rs:1095-1105`).

**Components.** `transport.rs` (probe classification, `Mode`, `validate`), `engine.rs` (`transfer_file`, `download_ranges`, `download_sequential`), `store.rs` (identity columns), migration 009, the capture identity check (`capture.rs:188-204`), the desktop and extension UI ("can resume" flag), and docs (`ARCHITECTURE.md:57`, `CLI.md:33`, `PLAN.md:127`).

**Options.** Pick by experiment E1; A can ship first regardless.

- **A. Chunked sequential with weak identity** (lowest risk; recommended first).
  - Identity is (final URL, total length from `Content-Range`, Last-Modified if present, weak ETag if present, Content-Type).
  - Fetch `Range: bytes=N-(N+chunk-1)` **one chunk at a time** on one connection, with the chunk set by policy (default 8–16 MiB) and keep-alive reuse.
  - Validate every 206: `Content-Range` start and total, the same Last-Modified and weak ETag, and the same Content-Type.
  - Journal chunks as ordinary 1 MiB extents through the existing writer pipeline (`storage.rs`). This makes sequential mode resumable and moves its writes off the curl thread (F1).
  - On restart: re-probe and compare identity. If anything differs, reset the generation, as today.
  - Gain: resumability and YouTube compatibility (item 2), but no parallelism.
- **B. Parallel ranges with weak identity.** A's identity, plus the existing ranged scheduler, with `If-Range: <Last-Modified>` (when the rule in RFC 9110 §13.1.5 is met) or per-response header comparison in place of `If-Match`. Gain: full acceleration. Risk: a server that changes content without changing Last-Modified or size can produce a mixed file. Only a trusted hash catches that, so only an expected hash, or a media-level validator for media, makes this case safe.
- **C. Resolver-supplied identity.** For media components, take identity from the resolver (yt-dlp `filesize`, plus `clen` and `lmt` in googlevideo URLs **[H]**: verify that these are stable). Use B's scheduler only for these jobs. A narrow scope gives a smaller blast radius.

**Implementation steps (A)**
1. Add `Mode::Chunk { offset, length, total, identity }` and validation in `Receiver::validate` (`transport.rs:124-203`).
2. Probe classification:
   - strong ETag → ranged, as today;
   - 206 with a valid total but no strong ETag → `chunked`;
   - 200 → sequential, as today.
   Record a new `sequential_reason` metric: `no_range`, `weak_etag`, `no_validator` or `size_unknown`.
3. Run chunked jobs through `download_ranges` with `connections = 1` and `request_span = chunk`, so they reuse the writer pipeline, the retained session and the overlapped verifier.
4. Migration: add a `validator` column (JSON) to `jobs`. Existing ranged jobs keep their strong ETag unchanged.
5. UI: show "Resumable" or "Restarts if paused" per job, both in the desktop app and in extension v5 `jobs` replies.

**Compatibility.** Old profiles keep working. New columns are nullable. Sequential jobs left mid-flight in an old profile restart, as before. The extension protocol is unchanged (the `can_resume` field already exists).

**Rollback.** Setting `weak_identity_mode` with values `off`, `chunked` or `parallel`. `off` restores today's behavior exactly.

**Acceptance criteria**
- W6 "no-ETag server": a 2 GiB download killed at 50% resumes with **no more than 16 MiB refetched**, and the output hash matches.
- W6 content-change cases: no mixed publication in any detectable case. The same-size, same-Last-Modified case is documented as undetectable without a trusted hash, and B's flag stays off for generic origins unless the owner explicitly accepts that.
- W1(b): design A gives transfer time no worse than today's sequential mode (within 5%) and far better recovery. Design B, if enabled, must beat A by at least 15% on 2 of 3 validator-less origins to justify its risk.
- All existing ranged and recovery tests are unchanged and passing.

**Experiment E1 (A versus B).**
- Survey 30 or more real public download URLs across categories (Linux ISO mirrors, GitHub release assets, object storage, game patch CDNs, file hosts). Use an inspector that only probes. Record ETag strength, Last-Modified, range support, and whether identity stays stable across 5 probes over 24 h.
- Run W1(b) under A and under B, 5 pairs each.
- Decide B's default from the stability rate and the measured gain.

### Item 2: honor the resolver's YouTube hints (F2)

**Components.** `media_pages.rs` (`Format`), `manifests::Track`/`Piece` (add an optional `chunk_size` and `headers`), `media.rs` (copy hints into each component's policy or request context), and `engine.rs` (use chunked mode, item 1A, for components with a chunk hint).

**Steps**
1. Parse `downloader_options.http_chunk_size` (clamp to 1–16 MiB) and `filesize` from the format JSON.
2. Parse `http_headers`. Keep only `User-Agent`, `Accept` and `Accept-Language` to start. Store them like the existing `RequestContext`: DPAPI-protected and origin-scoped. The origin is the format URL's host.
3. Run googlevideo components in chunked mode. Randomize each chunk to 95–100% of the hint, matching yt-dlp's downloader. Optionally allow 2–4 parallel chunk connections, gated by experiment E2.
4. Record per-component throughput, chunk count and HTTP statuses.

**Rollback.** Setting `media_resolver_hints` (on or off).

**Acceptance criteria**
- W5: a 20-minute 1080p two-track video completes, verified with ffprobe, with mean throughput of at least 80% of the calibrated line rate, or at least 3× today's sequential baseline on the same video.
- No 403 responses across 10 videos.
- Run IDM's video capture on the same videos, where available, as the comparison column.

**Experiment E2.** Compare 1, 2 and 4 parallel chunk connections per track, and two tracks fetched in parallel versus serially. Measure throughput and 403 or 429 rates over 10 videos at two times of day. Choose defaults from the data.

### Item 3: retry transient HTTP errors per range (F3, C2, C4)

**Components.** `transport.rs:125-137` (classify), `engine.rs:854-900` (ranged retry), `engine.rs:1046-1065` (sequential and chunked), probe retry in `transfer_file`.

**Steps**
1. Add a `transient_http` class: 500, 502, 504, 408, and 425 if seen. Keep 412 (`resource_changed`) and 416 as hard failures. 416 means the identity is invalid.
2. Treat `transient_http` like retryable transport errors. Use the existing per-block `failed_range` budget and `transport_retry_delay`, and honor Retry-After if it is present. After the budget is exhausted, enter the existing persistent recovery (`schedule_recovery`) with the time budget, rather than failing the job. A run of 5xx responses should be handled like a server outage, not like corruption.
3. Retry the probe up to 3 times with backoff for transient errors.
4. Metrics: count of statuses by class, already partly present in `http_statuses`.

**Rollback.** Setting `transient_http_retry` (on or off).

**Acceptance criteria**
- W6: injecting 502 on 5% of range requests (randomly) completes with a verified hash and no manual retry.
- Persistent 500 for 10 minutes leads to waiting and then success once the server recovers, within the recovery timeout.
- A 404 still fails immediately.

### Item 4: overlapped verification in sequential mode (F4)

**Components.** `engine.rs:987-1109`, `engine.rs:556-574`, `verification.rs`.

**Steps.** In sequential (and chunked) mode, open an independent reader as `download_ranges` does (`engine.rs:637-641`). Advance the `Verifier` as bytes are written and flushed. Remove the post-transfer `hash_extent`. Keep the file-identity check.

If item 1A lands first, chunked jobs already use the ranged path and this item reduces to the non-replayable sequential case.

**Acceptance criteria**
- On a 4 GiB loopback sequential case, `verification_tail_ms` is at most 1 s (today it is about full file size divided by disk read speed).
- Hashes are still verified from disk: a fault fixture that corrupts on-disk bytes after the write must still be caught.

### Item 5: parallel segments and lighter assembly for HLS/DASH (F5, F6)

**Components.** `media.rs` (`add_media_inner`, `execute_inner`), `engine.rs`, `storage.rs`, `media_helper.rs`.

**Options.** Pick by experiment E5.
- **A. Segment pool inside one parent.** One `Multi` for the parent. Each segment is a lease that writes to its own staging file in the workspace, using the writer pipeline and journaled extents per segment. Connections are reused across segments, with no per-segment probe (HLS and DASH segments are immutable within a VOD manifest; validate Content-Length and the 206 or 200 status) and no per-segment publication. Concurrency is 4 by default, with the same pacing and recovery as ranged jobs. Largest speed-up; more new code.
- **B. Parallel component jobs.** Keep one job per segment. Run up to N component jobs at once from `execute_inner`, each with its own `Multi`. Reuses existing code, but keeps the per-segment probe, fsync and publication costs.

**Assembly changes (both options)**
1. For single-piece tracks, skip the copy (`media.rs:471-509`). Pass the verified component path to ffmpeg while holding the existing deny-write handles.
2. For multi-piece tracks, use ffmpeg's concat demuxer over a generated list file, or stream into ffmpeg's stdin. Validate the result with the existing `validate_output`.
3. Skip re-hashing components that are still under the same deny-write handle since their own verification (`media.rs:449-470`). Re-hash only after a process restart.
4. Replace the per-64-KiB `stopped()` SQL query with the atomic flag.

**Rollback.** Settings `media_segment_concurrency` (1 restores today's behavior) and `media_direct_remux` (on or off).

**Acceptance criteria**
- W4: 600 segments of 6 s on loopback with a configured 30 ms RTT completes at least 4× faster than today at concurrency 4.
- On public HLS, at least 2× faster.
- Bytes read and written during assembly for a two-track YouTube job drop from about 5×/3× to about 2×/1×, measured by disk counters.
- Every existing media correctness and fault test passes.

**Experiment E5.** Prototype A and B against the same W4 loopback fixture. Measure wall time, fsync count and CPU. Choose A if it is at least 1.5× faster than B at equal concurrency. Otherwise choose B for lower risk.

### Item 6: concurrent downloads (F7)

**Components.** `scheduler.rs`, `engine.rs` (`engine.lock`, sessions), `application.rs:143-149` (`engine_busy`), `store.rs` (`next_queued`), the desktop queue UI.

**Options.** Pick by experiment E6.
- **A. One engine process, several jobs.** The scheduler runs up to K jobs on threads, each with its own `Multi`. A shared in-process token bucket applies the global speed limit, and a per-origin connection budget caps total connections per origin (for example 8). `engine.lock` is replaced by per-job locks (`transfer-{id}.lock` already exists, `engine.rs:270-280`) plus a scheduler lock.
- **B. Several worker processes.** One process per job. The global speed limit and origin budgets are coordinated through SQLite rows or shared memory. Stronger isolation, but harder rate control and a higher memory cost.

**Constraints for both options**
- Keep "one writer per job".
- Keep the retained-session lease semantics.
- Keep the single global speed ceiling (`scheduler.rs:45-49`).
- Keep queue windows and deadlines.
- Do not exceed per-origin pacing (`recovery.rs:126-166`).

**Rollback.** Setting `max_active_downloads`. A value of 1 restores today's behavior.

**Acceptance criteria**
- W3: 100 files of 1–5 MB from 2 origins complete at least 3× faster with K=4 than with K=1.
- W1 single large file: no regression.
- Global speed limit accuracy within ±5% with K=4.
- No `engine_busy` errors for independent manual starts.
- The full recovery suite passes with K=4.

**Experiment E6.** Prototype A, measure W3 and resource use, then decide whether B's isolation is worth its cost. Recommend A unless crash containment proves to be a real problem.

### Item 7: dynamic segmentation and slow-connection replacement (F8)

**Prerequisite.** Item 15's `tail_idle_slot_ms` metric: total slot-seconds where a slot is idle, there is no unassigned work, and the job is not finished. Run W1(a) and W1(c). Proceed only if the tail idle time or a straggler effect is at least 2% of wall time on any origin.

**Design**
1. When a slot is idle and no unassigned work remains, find the active lease with the most bytes still to receive. If that is at least 2 × `min_split` (default 8 MiB, tunable; aria2's equivalent defaults to 20 MiB), split it at a 1 MiB-aligned midpoint. This matches IDM's documented "half of the largest segment" rule.
2. Give each `Receiver` a shared `AtomicU64` end. When the original request reaches the new end, the write callback stops accepting bytes and the transfer is removed. The connection closes, which is the cost of splitting. The new request covers `[mid, old_end)` with the same identity checks.
3. Replace slow connections: if a lease's rolling 10 s throughput is below 25% of the median of the other active leases, and its remaining bytes are at least `min_split`, steal its back half as above.
4. The retry budget stays per 1 MiB block (`everyday.rs:96-144`), so regrouping cannot replenish it. Extend the existing regrouping test.

**Rollback.** Setting `work_stealing` (on or off).

**Acceptance criteria**
- W6 with one connection throttled to 10% speed: wall time within 10% of the unthrottled case. Today it is bounded by the slow lease.
- W1: median wall time improves, or stays within 2%, and the request count does not more than double.

### Item 8: explicit HTTP/2 and connection policy (F9)

**Steps**
1. Item 15 metrics: peak and time-weighted count of distinct concurrently open connections (track `CURLINFO_CONN_ID` or the local port per active handle), plus the protocol per request.
2. Experiment E3 on W1(a)/(c), 5 pairs per arm:
   - (a) default;
   - (b) multiplexing disabled for range requests (`CURLMOPT_PIPELINING` = nothing, or one easy handle per connection via `CURLOPT_FORBID_REUSE` while active);
   - (c) forced HTTP/1.1 for body requests;
   - (d) `PIPEWAIT=1` (an explicit single connection).
3. Choose the default per origin class from the data. Optionally persist the best policy per origin (learned profile, `docs/PERFORMANCE.md:85`).

**Acceptance criteria.** The chosen policy is no worse than the default on any tested origin, beyond the 5% band. The metric shows that the intended number of connections is actually open.

### Item 9: startup latency (F10)

**Steps**, each behind its own flag:
1. **Single probe per capture.** Store the prepare-time probe result (final URL, total, validator, timestamp) in the capture handoff. `transfer_file` reuses it when it is less than 60 s old and the handoff is committed. It still revalidates through the first body response's headers (Content-Range total and validator).
2. **Probe as the first segment.** Replace `Range: 0-0` with `Range: bytes=0-` on the first body request, through the body `Multi`. Classify the response from its headers as it arrives. If the response is ranged, cap this lease at the first `request_span` by aborting at the boundary, or keep it as the first lease under item 7. If it is sequential, continue without a second request.
3. **Prebuffer during the location dialog.** IDM documents doing this. Start the transfer into a profile staging file while the dialog is open, and move the staging file to the destination after the user chooses.
   - Same volume: rename.
   - Different volume: prebuffer only up to a cap (for example 64 MiB), then continue in a destination-volume staging file.
   - Cancel: delete the staging file.
   The browser's request must still be canceled only after commit (the current ownership protocol).
4. **Warm worker.** Measure the startup time of `ensure_queue_worker` (`application.rs:176-215`). If it exceeds 150 ms, replace the 25 ms polling with a named event or pipe handshake.

**Acceptance criteria**
- New `capture_timeline` metric: median click-to-first-body-byte at least 40% lower on W2.
- No duplicate downloads.
- The location-cancel and capture recovery tests from the 0.2.0 qualification still pass.
- Benchmarks report the defaults column (IDM prebuffer on) and the matched column.

### Item 10: desktop polling cost (F11)

**Steps**
1. **Measure first:** a micro-benchmark of `CryptUnprotectData` on the job blob sizes (1,000 calls), and a profile of `list_jobs` with a 1,000-job synthetic history.
2. Keep one long-lived `Store` in Tauri managed state, behind a `Mutex`. Stop calling `Store::open` per command and per second (`src-tauri/src/main.rs:23-25`, `:470-503`).
3. Add `Store::list_views()`: one joined query with no decryption. Use `display_url` and `job_origins`, and compute `retry_not_before` from the cooldown and recovery tables in SQL.
4. Incremental polling: add a monotonically increasing `jobs.version` (updated by trigger), and return only rows changed since the client's last version.
5. Poll at 750 ms only while the window is visible and jobs are active, and at 5 s otherwise. Virtualize the job list (`main.tsx:685`).

**Rollback.** Keep the old command name as a fallback for one release.

**Acceptance criteria**
- W8: idle desktop CPU time at least 80% lower than today with a 1,000-job history.
- `list_jobs` p95 latency at most 20 ms.
- UI output is identical (snapshot test of `JobView` fields).

### Item 11: storage path (F12, F13, F14, F17)

**Steps**
1. **Flush epochs.** The writer thread keeps applying writes. A flush thread holds a duplicated handle and runs `FlushFileBuffers` for epoch E while the writer continues into epoch E+1. Only extents completed before epoch E's flush began are committed in E's FULL transaction. Keep "data flush before journal" exactly.
2. Set `CURLOPT_BUFFERSIZE` to 256 KiB for body handles. Pool `Vec<u8>` buffers for `Command::Write`.
3. Stop flag: an `AtomicBool` set by the watcher, with database checks rate-limited to 250 ms in `should_stop` (`engine.rs:1111-1113`) and `media::stopped`.
4. `hash_extent`: positional reads with a 1 MiB heap buffer, with no `try_clone`/`seek` sharing the file pointer.

**Acceptance criteria**
- Loopback unshaped 4 GiB at 4 connections: CPU time at least 20% lower, and `backpressure_events` at least 50% lower.
- The slow-writer fault (`IDMXL_TEST_STORAGE_DELAY_MS`) still bounds the queue.
- Every crash-barrier test passes (`after_extent_flush`, `before_extent_commit`, `after_extent_commit`).

### Item 12: updater and installer without the PowerShell policy dependence (X1)

**Options**
- **A. Native Rust.** Verify Authenticode with `WinVerifyTrust` and match the signer thumbprint with `CryptQueryObject` and `CertGetCertificateContextProperty` (through `windows-sys`). Launch the NSIS installer directly from a small Rust helper (a CLI subcommand) that waits for the parent to exit, re-hashes and re-verifies the installer, and runs it. Move torrent association registration (`installer-hooks.nsh`, `register-torrents.ps1`) into a CLI subcommand that NSIS calls with `ExecWait`.
- **B. Minimal change.** Add `-ExecutionPolicy Bypass` (process scope) to each `powershell.exe` invocation. Faster, but still depends on PowerShell and fails where Group Policy forces a policy.

**Recommendation.** Ship B as a stopgap in the next build and A for the production release.

**Acceptance criteria.** On a **clean Windows 11 VM with the default Restricted policy**:
- signed update check, download, install and restart succeed;
- the `.torrent` and magnet association is registered;
- a tampered installer (one byte changed) is rejected;
- a wrong-thumbprint signature is rejected.

### Item 13: torrent worker (C5, C6, C7)

**Steps**
1. In the 10 s save loop (`service.py:585-588`), call `save_resume` only when `h.need_save_resume_data()` is true. Always save on pause, finish and close, as today.
2. **Recheck policy (experiment E7).** After an unclean shutdown, compare (a) a full recheck, as today, with (b) trusting resume data saved with `flush_disk_cache` and rechecking only pieces written after the last resume save. Use libtorrent's `unfinished_pieces` and the save timestamp. Kill the worker at random during writes 20 times, then check every piece. Adopt (b) only if no corrupt piece is ever reported as "have".
3. Bandwidth arbitration: optionally apply the global HTTP speed limit to the combined HTTP and torrent total. Evaluate the 512 KiB/s upload default on 3 public swarms against an unlimited upload, recording download rate.

**Acceptance criteria**
- Idle CPU and disk writes with 100 paused torrents at least 90% lower.
- E7 shows zero corrupt pieces before the recheck policy changes.

### Item 14: resolver startup (F15, X3)

**Steps**
1. Open `yt-dlp.exe` and `deno.exe` with deny-write sharing. Verify the hash once per (file id, size, last-write time). Cache the receipt in memory, and in the database for the CLI. Keep the handles open until the child exits.
2. Evaluate the `yt-dlp_win.zip` one-dir build: pin its hash, then measure the resolver's wall time over 20 resolutions against the one-file build.

**Acceptance criteria.** Median inspection time at least 30% lower, with the same outputs (same choice ids for the same video).

### Item 15: observability and the performance gate (enabler)

**Metrics to add** (to `performance.rs` and the job diagnostics, numeric only, no URLs):
- `capture_timeline`: browser event, host start, dialog shown and closed, probe start and end, commit, worker ready, first body byte, last byte, verification end, published.
- `sequential_reason`.
- `tail_idle_slot_ms`, `straggler_ms` (time from the last lease assignment to completion).
- `connections_open_peak`, `connections_open_time_weighted`, protocol per request.
- `transient_http_retries`, `chunk_count`.
- Media: per-segment overhead (probe, transfer, publication) and assembly bytes read and written.

**Fixtures:** W6 servers in `tests/serve_fixture.py`: transient 5xx, no ETag with Last-Modified, content swap, slow connection, HTTP/2 with a concurrency counter, and HLS with 600 segments plus configurable RTT.

**CI:** add a "performance smoke" job that runs paired loopback cases against the previous release binary and fails on threshold regressions (§3.3). Archive the metrics JSON as a CI artifact.

**Acceptance criteria.** The metrics appear in `--metrics` output. The fixtures are deterministic. The CI job is stable: less than 5% false-failure rate over 20 reruns.

### Item 16: hygiene

- Remove the dead branch at `engine.rs:1054-1063`.
- Exclude `*.test.cjs` and `package.json` from the bundled `browser-extension/` resource (`tauri.conf.json`).
- Create one error-code registry shared by `engine.rs:377-417` and `native_host.rs:472-513`.
- Cap the body length for chunked responses with no Content-Length (C3), using a free-space check that runs periodically.
- Cache the validated DNS answer per job for a short TTL (F16).
- Optional authenticated loopback proxy (X2): a random credential passed to yt-dlp through `--proxy http://user:pass@127.0.0.1:port`.
- Desktop torrent URL fetch through the engine's pinned `small_http` (X4).
- Optional explicit proxy support for corporate networks (X5). Keep it disabled for public-only browser jobs unless the user opts in.
- Docs: state that sequential mode differs from the ranged pipeline until item 1 lands; update `IDMXL-PROGRESS.md` and `docs/PERFORMANCE.md`.

---

## 5. Experiments that settle open choices

| ID | Question | Workload | Decision rule |
|---|---|---|---|
| E1 | Weak-identity parallel ranges (1B) or chunked only (1A)? | Origin survey of 30+ URLs; W1(b) 5 pairs per arm; W6 content swap | Enable B by default only if identity stays stable in at least 95% of surveyed origins **and** B beats A by at least 15% on 2 of 3 origins **and** the owner accepts the same-size, same-Last-Modified limit. Otherwise keep B opt-in or limited to resolver identity (1C) |
| E2 | Chunk parallelism for YouTube tracks | W5, 10 videos, 2 times of day | Pick the lowest connection count within 5% of the best throughput with zero 403/429 |
| E3 | HTTP/2 multiplexing versus separate connections versus HTTP/1.1 | W1(a), W1(c) | Per origin class, the arm with the best median outside noise; default stays curl's if differences fall within 5% |
| E5 | Segment pool (5A) or parallel component jobs (5B) | W4 loopback | A if it is at least 1.5× faster than B at equal concurrency; otherwise B |
| E6 | One engine process or several workers for concurrency | W3, W1, crash fixtures | A unless crash isolation failures appear |
| E7 | Torrent recheck after unclean shutdown | 20 random kills | Change only with zero false "have" pieces |
| E8 | Is work stealing worth it? | W1 tail metric, W6 slow connection | Implement item 7 if the tail or straggler effect is at least 2% of wall time on any origin, or the W6 slow-connection case is more than 25% slower than unthrottled |

---

## 6. Release gates for the next public build

1. Item 12 passes on a clean, default-policy VM.
2. Items 3 and 4 merged; the item 1A flag ships off, or on only after its acceptance criteria are met.
3. The full suite and the new W6 fixtures pass in CI on the exact release commit.
4. A matched and defaults IDM comparison under §3.2 for W1 (3 origins), W2, W3 and W5, with all samples published, including losses and failed runs.
5. The SBOM and notices are regenerated for any new dependency, such as a one-dir yt-dlp.
6. No claim of universal superiority. Report results per workload, as the existing reports already do.
