"""Compare two IDMXL engines on everyday workloads, using each one's own defaults.

Generated localhost data from a server with configured latency and per-connection
speed. Every output is hash-checked, then removed. This isolates engine behaviour;
it is not an internet speed test and says nothing about other download managers.

python scripts/benchmark-everyday.py --baseline old/idmxl.exe --candidate target/release/idmxl.exe
"""
import argparse
import ctypes
import hashlib
import http.server
import json
import multiprocessing
import os
import random
import statistics
import subprocess
import tempfile
import time
import wave
from pathlib import Path

MIB = 1024 * 1024
FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)
OLD = "Mon, 02 Nov 2026 10:00:00 GMT"


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        time.sleep(self.server.latency)  # one round trip to connect

    def log_message(self, *_):
        pass

    def handle(self):
        try:
            super().handle()
        except OSError:
            pass

    def do_GET(self):
        name = self.path.strip("/").split("/")[0]
        data, tags, rate = self.server.files[name]
        time.sleep(self.server.latency)
        value = self.headers.get("Range")
        start, end = 0, len(data) - 1
        ranged = value and tags is not None
        if ranged:
            start, end = map(int, value.removeprefix("bytes=").split("-"))
            end = min(end, len(data) - 1)
        self.send_response(206 if ranged else 200)
        if ranged:
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(data)}")
        for key, tag in tags or ():
            self.send_header(key, tag)
        self.send_header("Content-Length", str(end - start + 1))
        self.end_headers()
        began, view = time.perf_counter(), memoryview(data)
        for offset in range(start, end + 1, 65536):
            stop = min(offset + 65536, end + 1)
            self.wfile.write(view[offset:stop])
            if rate and end > start:
                time.sleep(max(0, began + (stop - start) / rate - time.perf_counter()))


def make(size, seed):
    return random.Random(seed).randbytes(size)


def serve(files, latency, ready):
    # Large bodies are generated here, not copied between processes.
    files = {name: ((make(*data) if isinstance(data, tuple) else data), tags, rate)
             for name, (data, tags, rate) in files.items()}
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    server.handle_error = lambda *_: None
    server.files, server.latency = files, latency
    ready.put(server.server_port)
    server.serve_forever()


def cpu_seconds(process):
    """Kernel plus user time of a finished process, from its still-open handle."""
    if os.name != "nt":
        return None
    times = [ctypes.c_ulonglong() for _ in range(4)]
    ctypes.windll.kernel32.GetProcessTimes(ctypes.c_void_p(int(process._handle)), *map(ctypes.byref, times))
    return (times[2].value + times[3].value) / 1e7


def call(engine, state, *args, text=None):
    result = subprocess.run([str(engine), "--state-dir", str(state), *map(str, args)], input=text, capture_output=True,
                            text=True, encoding="utf-8", creationflags=FLAGS, timeout=300)
    if result.returncode:
        raise RuntimeError(result.stderr.strip())
    return json.loads(result.stdout)


def file_case(names):
    def prepare(engine, state, root, base, files):
        outputs = []
        for index, name in enumerate(names):
            output = root / f"{index}.bin"
            call(engine, state, "add", "--url-stdin", "--replayable", "--output", output, text=f"{base}/{name}/{index}")
            outputs.append((output, files[name]))
        return outputs
    return prepare


def playlist_case(engine, state, root, base, files):
    output = root / "joined.m4a"
    source = f"{base}/list.m3u8"
    choice = call(engine, state, "media-inspect", text=json.dumps({"url": source}))["choices"][0]["id"]
    call(engine, state, "media-add", text=json.dumps({
        "url": source, "selection": choice, "audio_selection": None, "audio_url": None,
        "destination": str(output), "container": "m4a", "audio_only": True}))
    return [(output, None)]


def segments(encoder, count):
    """Clear AAC segments cut on frame boundaries, plus their playlist."""
    with tempfile.TemporaryDirectory() as folder:
        out, source = Path(folder) / "a.aac", Path(folder) / "a.wav"
        with wave.open(str(source), "wb") as sound:
            sound.setnchannels(2)
            sound.setsampwidth(2)
            sound.setframerate(48000)
            sound.writeframes(make(2 * 2 * 48000 * 12, 4))
        subprocess.run([str(encoder), "-nostdin", "-v", "error", "-i", str(source), "-c:a", "aac", "-b:a", "256k",
                        "-f", "adts", str(out)], check=True)
        data = out.read_bytes()
    frames, offset = [], 0
    while offset < len(data):
        size = ((data[offset + 3] & 3) << 11) | (data[offset + 4] << 3) | (data[offset + 5] >> 5)
        frames.append(data[offset:offset + size])
        offset += size
    body, files, lines = b"".join(frames), {}, ["#EXTM3U", "#EXT-X-TARGETDURATION:13"]
    for index in range(count):
        files[f"seg{index}.aac"] = (body, [("ETag", f'"{index}"')], 0)
        lines += [f"#EXTINF:{len(frames) * 1024 / 48000},", f"seg{index}.aac"]
    files["list.m3u8"] = ("\n".join([*lines, "#EXT-X-ENDLIST", ""]).encode(), None, 0)
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--latency-ms", type=float, default=40)
    parser.add_argument("--case", action="append")
    parser.add_argument("--encoder", type=Path, help="fixture encoder for the playlist case")
    parser.add_argument("--json", type=Path)
    options = parser.parse_args()
    tag = [("ETag", '"v1"')]
    files = {
        "medium": ((24 * MIB, 1), tag, 2.5 * MIB),
        "large": ((96 * MIB, 2), tag, 2.5 * MIB),
        "dated": ((48 * MIB, 3), [("Last-Modified", OLD)], 2.5 * MIB),
        "small": ((MIB, 4), tag, 2.5 * MIB),
        "plain": ((192 * MIB, 5), None, 0),
        "fast": ((128 * MIB, 6), tag, 0),
    }
    cases = {
        "24 MiB file": file_case(["medium"]),
        "96 MiB file": file_case(["large"]),
        "48 MiB file, no ETag": file_case(["dated"]),
        "24 files of 1 MiB": file_case(["small"] * 24),
        "192 MiB, one response, unlimited": file_case(["plain"]),
        "128 MiB, ranges, unlimited": file_case(["fast"]),
    }
    if options.encoder:
        files |= segments(options.encoder, 120)
        cases["120-segment playlist"] = playlist_case
    digests = {name: hashlib.sha256(make(*data) if isinstance(data, tuple) else data).digest()
               for name, (data, _, _) in files.items()}
    ready = multiprocessing.Queue()
    server = multiprocessing.Process(target=serve, args=(files, options.latency_ms / 1000, ready), daemon=True)
    server.start()
    base = f"http://127.0.0.1:{ready.get(timeout=60)}"
    engines = {"baseline": options.baseline.resolve(), "candidate": options.candidate.resolve()}
    report = {"latency_ms": options.latency_ms, "cases": {},
              "engines": {k: hashlib.sha256(v.read_bytes()).hexdigest() for k, v in engines.items()}}
    try:
        for name, prepare in cases.items():
            if options.case and name not in options.case:
                continue
            rows = {label: [] for label in engines}
            for repeat in range(options.repeats):
                for label in list(engines)[::1 if repeat % 2 == 0 else -1]:
                    with tempfile.TemporaryDirectory(prefix="idmxl-everyday-", ignore_cleanup_errors=True) as folder:
                        root = Path(folder)
                        outputs = prepare(engines[label], root / "state", root, base, digests)
                        began = time.perf_counter()
                        process = subprocess.Popen([str(engines[label]), "--state-dir", str(root / "state"), "queue-run"],
                                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, creationflags=FLAGS)
                        _, error = process.communicate(timeout=300)
                        elapsed = time.perf_counter() - began
                        good = process.returncode == 0 and all(
                            path.is_file() and digest in (None, hashlib.file_digest(path.open("rb"), "sha256").digest())
                            for path, digest in outputs)
                        rows[label].append({"seconds": round(elapsed, 3), "cpu_seconds": cpu_seconds(process), "verified": good})
            report["cases"][name] = rows
            middle = {k: statistics.median(r["seconds"] for r in v) for k, v in rows.items()}
            processor = {k: statistics.median(r["cpu_seconds"] or 0 for r in v) for k, v in rows.items()}
            checks = {k: f"{sum(r['verified'] for r in v)}/{len(v)}" for k, v in rows.items()}
            print(f"{name:34} {middle['baseline']:8.2f}s -> {middle['candidate']:7.2f}s  "
                  f"({middle['baseline'] / middle['candidate']:4.1f}x)  CPU {processor['baseline']:.2f} -> {processor['candidate']:.2f}s  "
                  f"verified {checks['baseline']} -> {checks['candidate']}", flush=True)
    finally:
        server.terminate()
    if options.json:
        options.json.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
