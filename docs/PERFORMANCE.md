# Download performance

The engine fetches reusable HTTP(S) files with conditional ranges and verifies
the resulting file before publication. Performance depends on the source,
network and storage; acceleration is conditional. Browser-assisted transfers use
the browser's transport and do not receive these native-engine optimizations.

Measured results and preview qualification are recorded in
[PERFORMANCE-RESULTS.md](PERFORMANCE-RESULTS.md).

## Transfer pipeline

- Recovery extents remain **1 MiB**, preserving existing saved downloads.
- For files from 32 MiB to less than 512 MiB, HTTP requests group extents into
  **4–16 MiB leases**. Files at least 512 MiB use **4–128 MiB leases**, reducing
  request overhead and exposure to request-rate limits. The final remainder can
  be shorter. Recovery blocks and memory limits do not grow with these leases.
  The scheduler shrinks leases as the remaining work decreases and never spans
  an already verified saved extent. Smaller files divide what is left between
  twice the connection ceiling, in whole 1 MiB blocks.
- Receive callbacks enqueue validated bytes in a **16 MiB bounded queue**. A
  storage worker coalesces positional writes into at most **128 KiB per active
  range**, computes block hashes, and announces only completely written blocks.
  When the queue fills, libcurl is paused and later resumes the unaccepted
  callback exactly once. Extra memory used by TLS/HTTP libraries and operating
  system socket buffers is separate from this owned-queue bound.
- Completed extents are checkpointed together after **32 MiB** or **2 seconds**
  for files at least 32 MiB; smaller files use **8 MiB** or **500 ms**. The
  worker checks the thresholds between queued messages, so a threshold can be
  exceeded by the last message. Pause, transfer failure and normal completion
  flush the remaining complete extents. Partial blocks are fetched again.
- Every durable batch follows **write → data flush → FULL SQLite transaction**.
  Checkpoint totals use idempotent deltas, rather than rescanning all extents.
- Writes and checkpoints run on the storage worker, allowing network reception
  to continue through short disk stalls. Per-request end markers precede retry
  data in the same FIFO, so old incomplete buffers cannot overwrite a retry.
  Pause/cancel drain accepted work, save complete blocks and join both workers;
  they never publish an unfinished destination. A slow or failed disk still
  limits total completion time once bounded buffering is exhausted.
- A separate SQLite connection uses NORMAL synchronization for transient
  speed/received/ETA updates and request-start counters. Admission obtains writer
  ownership before reading the latest committed retry budget. Failed-retry
  budgets, recovery extents, identity and publication keep FULL synchronization.
  Recovery resets transient progress; a power loss can roll back recent start
  counters, but cannot replenish a previously durable failed-retry budget.
- An independent read handle hashes the growing completed prefix in a worker
  thread. Standard whole-file SHA-256 is retained; chunk digests are not combined
  as a substitute. Publication waits for the completed file, data flush, final
  digest comparison and publication-intent transaction.
- On Windows, the active staging writer permits other readers but excludes
  external writers/deletion. The verifier checks file identity before starting.
  It owns its read cursor. Across server cooldowns and scheduler handoffs, the
  same process can retain that handle, validated extents and incremental SHA-256
  worker. Reuse requires matching remote identity, generation, path, file length
  and every persisted extent. A per-job lease prevents competing workers from
  claiming this retained state while another job uses the profile engine lock.
  The cache holds at most eight jobs; eviction releases ownership and requires
  normal validation next time. User pause/cancel, failure and worker exit release
  it. Other platforms continue to validate saved blocks on every resume.
- Queued downloads keep running past the scheduling quantum. Only a job in
  another queue, or one with a higher priority, can take a turn when every slot
  is in use. Queue windows and user controls still stop a transfer promptly.
- Available request slots are refilled immediately. Idle retry waits remain
  bounded. Server rejections enter persistent automatic recovery with shared
  origin cooldowns and request pacing; see [RECOVERY.md](RECOVERY.md).

Larger checkpoint batches trade fewer storage barriers for more refetching
after an abrupt exit. A process exit can lose recent uncommitted progress; saved extents are
never advertised as durable before their data flush. Saved blocks are hashed
again after process restart or loss of the exclusive validated session.
Hardware power-loss behavior remains a separate qualification.

## Which files are resumable and accelerated

A file is fetched in ranges when the server answers a range probe and gives an
identity that cannot silently change: a strong ETag, or a `Last-Modified` date
that RFC 9110 section 8.8.2.2 allows a client to treat as strong (the response's
own `Date` is at least a minute later). Every range repeats that identity as
`If-Match` or `If-Unmodified-Since`, and every response is checked against it.

- A large file that carries an identity but ignored the probe is asked again,
  up to twice. Some caches answer the first range for a file they do not hold
  yet with the whole file and later ranges correctly.
- If ranges are honoured only for the probe, or mirrors report different dates,
  the job starts over as one response instead of failing or mixing versions. A
  changed ETag is still reported as a changed file.
- Everything else uses one response and starts over if interrupted. The desktop
  says so on the Pause button. `sequential_reason` in the metrics records why.

One response is verified from disk while it arrives, like ranges, so there is no
second pass over the file after the download.

## Connection policy

The ceiling is **1–8 connections**, and new reusable jobs use eight. A download
opens four at once. Automatic mode then tries more and keeps them only when
speed improves by at least 10%; failed trials are repeated less and less often.
Each request has its own connection. HTTP/2 multiplexing is off for file data,
because several streams in one connection share one congestion window and one
per-connection server limit. Idle connections are reused between jobs, and the
probe's connection carries the first range. Browser-initiated requests use a
separate pool from jobs the user added directly.

When nothing is left to assign, an idle connection takes the far half of the
response that would finish last, if that saves at least three seconds. A silent
connection keeps only the block it is on. Splits stop once a server has asked
for fewer requests.

A 429 or 503 stops new requests, not the responses already arriving. The job
releases its place in the queue only when nothing is left to receive.

The queue runs up to three downloads together (**Downloads at once**, 1–8, or
`queue-parallel`). Files that run together use at most four connections each. A
server that recently rejected requests gets one download at a time. A global
speed limit runs one download, so the ceiling stays exact.

HTTP/3, learned per-server profiles and cross-origin mirrors are not enabled.

## Diagnostics and controlled experiments

For a native file job:

```powershell
.\target\release\idmxl.exe run <job-id> --connections 4 --metrics .\run-metrics.json
```

The metrics destination must be a new file. Metrics contain numeric phase costs,
request and checkpoint counts, newly created connection counts and HTTP version
counts. They omit URLs, source tokens, cookies and output filenames. Connection
and protocol information covers finished body requests; interrupted active
requests may be absent. Probe timing is separate.

`download_ms` excludes resume validation and the remaining verifier wait.
Checkpoint, storage, callback and request-accounting costs are sub-costs of
downloading and may overlap across threads; do not add them to the phase total.
`callback_write_ms` records enqueue work for asynchronous range transfers;
`storage_write_ms`/`storage_hash_ms` record worker activity and
`storage_drain_ms` records the remaining writer wait at the end. Queue peak and
backpressure counters permit bounded-buffer qualification.
Per-request DNS/connect/TLS/first-byte fields
are sums of libcurl's cumulative request timestamps, can overlap across requests,
and must not be interpreted as an additive wall-time breakdown. Diagnostics add
measurement overhead and should also be compared with an uninstrumented run.

Optional CLI-only experiment controls:

```powershell
# Group up to 8 recovery blocks per HTTP request.
.\target\release\idmxl.exe run <job-id> --request-mib 8

# Request HTTP/1.1, or attempt HTTP/2 over TLS with fallback.
.\target\release\idmxl.exe run <job-id> --http-version http1
.\target\release\idmxl.exe run <job-id> --http-version http2
```

These preferences affect body requests. The initial safe probe retains its
established negotiation and identity checks. `--request-mib` accepts 1–32; it
does not change recovery-block size. Diagnostic output is for native file jobs,
not multi-component media parents.

## Everyday comparison

`scripts/benchmark-everyday.py` runs two engines through the queue with their own
defaults: files with and without an ETag, many small files, an unlimited single
response and a segmented playlist. The local server has a configured latency and
a per-connection speed. Every output is hash-checked. Results are in
[PERFORMANCE-RESULTS.md](PERFORMANCE-RESULTS.md).

## Reproducing the engine comparison

Keep a byte-identical copy of the previous release and build the candidate in
release mode, then run:

```powershell
python .\scripts\benchmark-performance.py --baseline C:\bench\baseline.exe --candidate .\target\release\idmxl.exe --output .\.local\performance-run --repeats 3 --warmup
```

The output directory must not already exist. The script alternates randomized
paired runs over generated, block-distinct local data. Every result is checked
against the reference digest before its owned payload is individually removed.
It retains isolated profiles, raw replies, metrics, binary hashes and summaries.
It never opens the normal application history. `--warmup` retains one excluded,
verified generated warm-up per engine. Repeat `--case <name>` to select local
cases when investigating a specific result.

`--public` additionally downloads the fixed 399 MB Blender test ZIP per engine
and repetition, using its pinned publisher SHA-256. `--only-public` runs that
case alone. Three public pairs consume about 2.4 GB of payload. The ZIP is never
executed. This compares two IDMXL engines; it does not establish a win over IDM.
Local rate settings are fixture ceilings until independently calibrated.

Required qualification includes old-profile resume, grouped-request truncation,
retry-budget persistence across regrouping/restarts, wrong hashes, storage
errors, TLS/HTTP2, pause/cancel, and abrupt exits around data/metadata/publication
barriers. A broad IDM superiority claim requires contemporary multi-origin
paired product measurements, not a comparison with an earlier day's IDM time.
