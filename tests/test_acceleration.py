"""Speed and self-recovery behaviour, on a keep-alive server that can misbehave.

Generated localhost data only. Every completed file is compared with its source.
"""
import collections
import email.utils
import hashlib
import http.server
import importlib.util
import json
import os
from pathlib import Path
import random
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
EXE = Path(os.environ.get("IDMXL_EXE", ROOT / "target" / "debug" / ("idmxl.exe" if os.name == "nt" else "idmxl")))
MIB = 1024 * 1024
OLD = "Mon, 02 Nov 2026 10:00:00 GMT"
NEW = "Tue, 03 Nov 2026 10:00:00 GMT"
FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def payload(size, seed):
    return random.Random(seed).randbytes(size)


SMALL = payload(6 * MIB + 77, 1)
LARGE = payload(40 * MIB + 123, 2)
OTHER = payload(len(LARGE), 3)


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        with self.server.guard:
            self.server.connections += 1

    def log_message(self, *_):
        pass

    def handle(self):
        try:
            super().handle()
        except OSError:
            pass

    def reply(self, status, headers=(), body=b""):
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        server = self.server
        path = urlsplit(self.path).path
        value = self.headers.get("Range")
        probe = value == "bytes=0-0"
        with server.guard:
            if not probe:
                server.counts[path] += 1
                server.ranges[path].append(value)
            number = server.counts[path]
            server.seen[path] = dict(self.headers)
        data, tags = server.route(path, number, probe)
        if data is None:
            self.reply(404)
            return
        rejection = None if probe else server.reject(path, value, number)
        if rejection:
            self.reply(*rejection)
            return
        start, end = 0, len(data) - 1
        if value and "ignore-range" not in path:
            start, end = map(int, value.removeprefix("bytes=").split("-"))
            end = min(end, len(data) - 1)
        self.send_response(206 if value and "ignore-range" not in path else 200)
        if value and "ignore-range" not in path:
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(data)}")
        for name, tag in tags:
            self.send_header(name, tag)
        self.send_header("Content-Length", str(end - start + 1))
        self.end_headers()
        with server.guard:
            server.active[path] += 1
            server.total_active += 1
            server.peak = max(server.peak, server.total_active)
        try:
            sent = 0
            step = 65536
            rate = 0 if probe else server.rate(path, start, number)
            began = time.perf_counter()
            stop_after = None if probe else server.cut(path, number)
            for offset in range(start, end + 1, step):
                if stop_after is not None and sent >= stop_after:
                    self.close_connection = True
                    self.connection.shutdown(socket.SHUT_RDWR)
                    return
                block = data[offset:min(offset + step, end + 1)]
                self.wfile.write(block)
                sent += len(block)
                with server.guard:
                    server.sent[path] += len(block)
                if rate:
                    time.sleep(max(0, began + sent / rate - time.perf_counter()))
        finally:
            with server.guard:
                server.active[path] -= 1
                server.total_active -= 1


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address=("127.0.0.1", 0)):
        super().__init__(address, Handler)
        self.guard = threading.Lock()
        self.connections = self.total_active = self.peak = 0
        self.counts, self.sent, self.active = (collections.Counter() for _ in range(3))
        self.ranges = collections.defaultdict(list)
        self.seen = {}
        self.files = {}
        self.default_rate = 0

    def handle_error(self, *_):
        pass

    # Each test replaces only the behaviour it needs.
    def route(self, path, number, probe):
        return self.files.get(path, (None, ()))

    def reject(self, path, value, number):
        return None

    def rate(self, path, start, number):
        return self.default_rate

    def cut(self, path, number):
        return None


class AccelerationTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / ".test-output"
        scratch.mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix="idmxl-accel-", dir=scratch)
        self.directory = Path(self.temp.name)
        self.state = self.directory / "state"
        self.server = self.serve()
        self.processes = []

    def serve(self, address=("127.0.0.1", 0)):
        server = Server(address)
        server.files = {
            "/etag": (LARGE, [("ETag", '"v1"')]),
            "/dated": (LARGE, [("Last-Modified", OLD)]),
            "/node": (SMALL, [("ETag", 'W/"6-abc"'), ("Last-Modified", OLD)]),
        }
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
        return server

    def tearDown(self):
        for process in self.processes:
            if process.poll() is None:
                process.kill()
            process.communicate(timeout=10)
        self.server.shutdown()
        self.server.server_close()
        self.temp.cleanup()

    def command(self, *args, success=True, input=None):
        result = subprocess.run([str(EXE), "--state-dir", str(self.state), *map(str, args)], input=input, text=True,
                                encoding="utf-8", capture_output=True, timeout=60, creationflags=FLAGS)
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        return result

    def add(self, path, name=None, replayable=True, server=None):
        base = f"http://127.0.0.1:{(server or self.server).server_port}"
        return self.command("add", "--url-stdin", "--output", self.directory / (name or path.strip("/") + ".bin"),
                            *(["--replayable"] if replayable else []), input=base + path)

    def start(self, *args):
        process = subprocess.Popen([str(EXE), "--state-dir", str(self.state), *map(str, args)], stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True, encoding="utf-8", creationflags=FLAGS)
        self.processes.append(process)
        return process

    def finish(self, process, timeout=60):
        out, err = process.communicate(timeout=timeout)
        self.assertEqual(process.returncode, 0, err)
        return json.loads(out)

    def run_measured(self, job, *options):
        report = self.directory / f"metrics-{time.monotonic_ns()}.json"
        view = self.command("run", job["id"], "--metrics", report, *options)
        return view, json.loads(report.read_text())

    def check(self, view, data):
        self.assertEqual(view["state"], "completed")
        actual = Path(view["destination"]).read_bytes()
        self.assertEqual(len(actual), len(data))
        self.assertEqual(hashlib.sha256(actual).digest(), hashlib.sha256(data).digest())
        self.assertEqual(view["sha256"], hashlib.sha256(data).hexdigest())

    def wait_for(self, condition, message, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = condition()
            if value:
                return value
            time.sleep(0.03)
        self.fail(message)

    # Resuming and accelerating files without a strong ETag

    def test_dated_file_uses_parallel_ranges_and_resumes_after_process_loss(self):
        self.server.default_rate = 2 * MIB
        job = self.add("/dated")
        process = self.start("run", job["id"], "--connections", "4")
        saved = self.wait_for(lambda: (lambda n: n if n >= 8 * MIB else 0)(
            int(self.command("show", job["id"])["durable_bytes"])), "no saved progress")
        process.kill()
        process.communicate(timeout=10)
        self.assertGreaterEqual(self.server.peak, 3)
        self.server.default_rate = 0
        saved = int(self.command("show", job["id"])["durable_bytes"])
        before = self.server.sent["/dated"]
        view = self.command("run", job["id"], "--connections", "4")
        self.check(view, LARGE)
        self.assertEqual(view["mode"], "ranged")
        self.assertLessEqual(self.server.sent["/dated"] - before, len(LARGE) - saved + MIB)
        self.assertEqual(self.server.seen["/dated"].get("If-Unmodified-Since"), OLD)

    def test_weak_etag_with_an_old_date_is_ranged(self):
        view = self.command("run", self.add("/node")["id"])
        self.check(view, SMALL)
        self.assertEqual(view["mode"], "ranged")

    def test_date_that_could_still_change_is_not_an_identity(self):
        self.server.files["/fresh"] = (SMALL, [("Last-Modified", email.utils.formatdate(usegmt=True))])
        view, report = self.run_measured(self.add("/fresh"))
        self.check(view, SMALL)
        self.assertEqual(view["mode"], "sequential")
        self.assertEqual(report["sequential_reason"], "no_range_or_validator")

    def test_mirrors_that_disagree_about_the_date_still_complete(self):
        self.server.route = lambda path, number, probe: (
            LARGE, [("Last-Modified", OLD if probe or number % 2 else NEW)])
        view, report = self.run_measured(self.add("/mirrors"))
        self.check(view, LARGE)
        self.assertEqual(view["mode"], "sequential")
        self.assertEqual(report["sequential_reason"], "inconsistent_ranges")

    def test_file_replaced_during_the_download_is_never_mixed(self):
        replaced = threading.Event()
        self.server.default_rate = 4 * MIB
        self.server.route = lambda path, number, probe: (
            (OTHER, [("Last-Modified", NEW)]) if replaced.is_set() else (LARGE, [("Last-Modified", OLD)]))
        job = self.add("/replaced")
        process = self.start("run", job["id"], "--connections", "2")
        self.wait_for(lambda: int(self.command("show", job["id"])["durable_bytes"]) >= 4 * MIB, "no progress")
        self.server.default_rate = 0
        replaced.set()
        self.check(self.finish(process), OTHER)

    def ignore_ranges_when(self, condition):
        real = Handler.do_GET

        def cold(handler):
            value = handler.headers.get("Range")
            if value and condition(value):
                del handler.headers["Range"]
            real(handler)
        Handler.do_GET = cold
        self.addCleanup(setattr, Handler, "do_GET", real)

    def test_cold_cache_that_ignores_the_first_range_is_asked_again(self):
        answers = iter([True, False, False, True])
        self.ignore_ranges_when(lambda value: next(answers, False))
        view, report = self.run_measured(self.add("/etag"), "--connections", "4")
        self.check(view, LARGE)
        self.assertEqual(view["mode"], "ranged")
        self.assertEqual(report["http_statuses"].get("200"), 1)

    def test_server_that_honours_only_the_probe_still_completes(self):
        self.ignore_ranges_when(lambda value: value != "bytes=0-0")
        view, report = self.run_measured(self.add("/etag"), "--connections", "2")
        self.check(view, LARGE)
        self.assertEqual(report["sequential_reason"], "inconsistent_ranges")

    # Trouble that should not need the user

    def test_brief_server_errors_are_retried_without_failing(self):
        self.server.reject = lambda path, value, number: (
            (random.Random(number).choice([500, 502, 504]),) if number in (1, 3, 4, 7) else None)
        view, report = self.run_measured(self.add("/etag"), "--connections", "4")
        self.check(view, LARGE)
        self.assertEqual(sum(n for s, n in report["http_statuses"].items() if s.startswith("5")), 4)

    def test_probe_survives_a_brief_error_but_reports_a_missing_file_at_once(self):
        failures = iter([True, True])
        original = self.server.files["/node"]
        broken = {"left": 2}
        real = Handler.do_GET

        def flaky(handler):
            if handler.headers.get("Range") == "bytes=0-0" and broken["left"]:
                broken["left"] -= 1
                handler.reply(502)
            else:
                real(handler)
        Handler.do_GET = flaky
        self.addCleanup(setattr, Handler, "do_GET", real)
        self.check(self.command("run", self.add("/node")["id"]), original[0])
        began = time.monotonic()
        self.assertIn("http_request_failed", self.command("run", self.add("/gone")["id"], success=False).stderr)
        self.assertLess(time.monotonic() - began, 2)

    def test_server_that_limits_each_response_still_finishes(self):
        # Every body is cut after 1.5 MiB. Each attempt makes progress, so the retry
        # budget of blocks that were never reached must stay untouched.
        self.server.cut = lambda path, number: 3 * MIB // 2
        view = self.command("run", self.add("/etag")["id"], "--connections", "2", "--request-mib", "16")
        self.check(view, LARGE)

    def test_lost_connection_waits_and_continues_from_saved_data(self):
        self.server.default_rate = 4 * MIB
        job = self.add("/etag")
        process = self.start("run", job["id"], "--connections", "2")
        self.wait_for(lambda: int(self.command("show", job["id"])["durable_bytes"]) >= 8 * MIB, "no progress")
        address = self.server.server_address
        self.server.cut = lambda path, number: 0
        self.server.shutdown()
        self.server.server_close()
        self.wait_for(lambda: self.command("show", job["id"])["state"] == "waiting", "never waited", 40)
        saved = int(self.command("show", job["id"])["durable_bytes"])
        self.assertGreaterEqual(saved, 8 * MIB)
        self.server = self.serve(address)
        self.check(self.finish(process), LARGE)
        self.assertLessEqual(self.server.sent["/etag"], len(LARGE) - saved + MIB)

    # Keeping the line full

    def test_slow_last_connection_hands_its_tail_to_an_idle_one(self):
        # The third request is 30 times slower than its neighbours.
        self.server.rate = lambda path, start, number: 0.4 * MIB if number == 3 else 12 * MIB
        began = time.monotonic()
        view, report = self.run_measured(self.add("/etag"), "--connections", "4", "--request-mib", "10")
        elapsed = time.monotonic() - began
        self.check(view, LARGE)
        self.assertGreater(report["range_splits"], 0)
        self.assertLess(elapsed, 15, "ten MiB at the slow rate alone takes 25 seconds")

    def test_rejection_does_not_interrupt_responses_that_still_arrive(self):
        self.server.default_rate = 3 * MIB
        rejected = []

        def reject(path, value, number):
            if number == 4:
                rejected.append(self.server.total_active)
                return (429, [("Retry-After", "2")])
        self.server.reject = reject
        view, report = self.run_measured(self.add("/etag"), "--connections", "4", "--request-mib", "12")
        self.check(view, LARGE)
        self.assertEqual(rejected, [3])
        self.assertEqual(report["throttle_holds"], 1)
        self.assertEqual(report["recovery_schedules"], [])
        # Nothing already received was requested again.
        self.assertLessEqual(self.server.sent["/etag"], len(LARGE) + 1)

    def test_download_opens_several_connections_at_once_and_reuses_the_probe(self):
        self.server.default_rate = 8 * MIB
        job = self.add("/etag")
        self.assertEqual(job["policy"]["connections"], 8)
        view, report = self.run_measured(job, "--connections", "4", "--adaptive")
        self.check(view, LARGE)
        self.assertEqual(report["peak_connections"], 4)
        self.assertEqual(self.server.connections, 4, "the probe's connection carries the first range")

    def test_single_response_is_verified_while_it_arrives(self):
        self.server.files["/plain"] = (LARGE, ())
        self.server.default_rate = 20 * MIB
        view, report = self.run_measured(self.add("/plain"))
        self.check(view, LARGE)
        self.assertEqual(report["requests"], 1)
        self.assertLess(report["verification_tail_ms"], 150)

    # Several downloads together

    def test_queue_runs_downloads_together_up_to_its_limit(self):
        self.server.default_rate = 2 * MIB
        for index in range(5):
            self.server.files[f"/file-{index}"] = (SMALL, [("ETag", f'"{index}"')])
        jobs = [self.add(f"/file-{index}") for index in range(5)]
        self.assertEqual(self.command("queue-parallel", 2)["active_downloads"], 2)
        self.command("queue-parallel", 0, success=False)
        worker = self.start("queue-run")
        together = 0
        while worker.poll() is None:
            states = [job["state"] for job in self.command("list")]
            together = max(together, sum(state in ("downloading", "verifying") for state in states))
        self.finish(worker)
        self.assertEqual(together, 2)
        for job in jobs:
            self.check(self.command("show", job["id"]), SMALL)
        self.assertEqual(list(self.state.glob("transfer-*.lock")), [])

    def test_global_speed_limit_keeps_one_download_under_the_ceiling(self):
        for index in range(2):
            self.server.files[f"/file-{index}"] = (SMALL, [("ETag", f'"{index}"')])
        jobs = [self.add(f"/file-{index}") for index in range(2)]
        self.command("queue-limit", 3 * MIB)
        began = time.monotonic()
        worker = self.start("queue-run")
        together = 0
        while worker.poll() is None:
            together = max(together, sum(self.server.active[f"/file-{i}"] > 0 for i in range(2)))
            time.sleep(0.01)
        self.finish(worker)
        self.assertEqual(together, 1)
        self.assertGreater(time.monotonic() - began, 2 * len(SMALL) / (3 * MIB) * 0.7)
        for job in jobs:
            self.check(self.command("show", job["id"]), SMALL)

    def test_different_jobs_run_side_by_side_but_one_job_has_one_owner(self):
        self.server.default_rate = 2 * MIB
        self.server.files["/second"] = (SMALL, [("ETag", '"s"')])
        first, second = self.add("/etag"), self.add("/second")
        process = self.start("run", first["id"], "--connections", "2")
        self.wait_for(lambda: self.command("show", first["id"])["state"] == "downloading", "never started")
        self.assertIn("engine_busy", self.command("run", first["id"], success=False).stderr)
        self.server.rate = lambda path, start, number: 0 if path == "/second" else 2 * MIB
        self.check(self.command("run", second["id"]), SMALL)
        self.assertEqual(self.command("show", first["id"])["state"], "downloading")
        self.server.rate = lambda path, start, number: 0
        self.check(self.finish(process), LARGE)


HELPERS = EXE.parent / "media"
ENCODER = Path(os.environ.get("IDMXL_FIXTURE_ENCODER", ROOT / "../../work/media-build/fixture-encoder/ffmpeg.exe"))


@unittest.skipUnless((HELPERS / "ffprobe.exe").is_file() and ENCODER.is_file(),
                     "Run scripts/test.ps1 -Media to build the controlled helpers and fixture-only encoder.")
class SegmentTests(AccelerationTests):
    """A clear playlist whose segments are joined without conversion."""
    COUNT = 60

    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location("everyday", ROOT / "scripts/benchmark-everyday.py")
        everyday = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(everyday)
        cls.playlist = {f"/{name}": (data, tags or ()) for name, (data, tags, _) in
                        everyday.segments(ENCODER, cls.COUNT).items()}

    def setUp(self):
        super().setUp()
        self.server.files |= self.playlist
        self.size = sum(len(self.server.files[f"/seg{i}.aac"][0]) for i in range(self.COUNT))

    def add_playlist(self):
        source = f"http://127.0.0.1:{self.server.server_port}/list.m3u8"
        choice = self.command("media-inspect", input=json.dumps({"url": source}))["choices"][0]["id"]
        return self.command("media-add", input=json.dumps({
            "url": source, "selection": choice, "audio_selection": None, "audio_url": None,
            "destination": str(self.directory / "joined.m4a"), "container": "m4a", "audio_only": True}))

    def frames(self, path):
        out = subprocess.run([str(HELPERS / "ffprobe.exe"), "-v", "error", "-count_packets", "-show_entries",
                              "stream=nb_read_packets", "-of", "csv=p=0", str(path)], capture_output=True, text=True,
                             check=True, creationflags=FLAGS).stdout
        return int(out.strip().strip(","))

    def check_joined(self, view):
        self.assertEqual(view["state"], "completed", view)
        output = Path(view["destination"])
        self.assertEqual(hashlib.sha256(output.read_bytes()).hexdigest(), view["sha256"])
        body = self.server.files["/seg0.aac"][0]
        frames = offset = 0
        while offset < len(body):
            offset += ((body[offset + 3] & 3) << 11) | (body[offset + 4] << 3) | (body[offset + 5] >> 5)
            frames += 1
        self.assertEqual(self.frames(output), frames * self.COUNT)

    def test_segments_arrive_together_over_a_few_connections(self):
        self.server.default_rate = 4 * MIB
        job = self.add_playlist()
        self.assertEqual(job["policy"]["connections"], 8)
        before = self.server.connections
        self.check_joined(self.command("run", job["id"], "--connections", "6"))
        self.assertGreaterEqual(self.server.peak, 4)
        self.assertLessEqual(self.server.connections - before, 6)
        for index in range(self.COUNT):
            self.assertEqual(self.server.ranges[f"/seg{index}.aac"], [None], "one plain request, no probe")

    @unittest.skipUnless(os.environ.get("IDMXL_FAULT_EXE"), "Run scripts/test.ps1 -Faults for boundary exits")
    def test_finished_segments_survive_a_crash_before_they_are_renamed(self):
        job = self.add_playlist()
        env = dict(os.environ, IDMXL_FAULT="after_segment_intent", IDMXL_TEST_MEDIA_DIR=str(HELPERS))
        result = subprocess.run([os.environ["IDMXL_FAULT_EXE"], "--state-dir", str(self.state), "run", job["id"]],
                                env=env, capture_output=True, timeout=60, creationflags=FLAGS)
        self.assertEqual(result.returncode, 86, result.stderr)
        before = sum(self.server.sent.values())
        self.check_joined(self.command("run", job["id"], "--connections", "6"))
        self.assertLess(sum(self.server.sent.values()) - before, self.size, "the recorded group is not fetched again")

    def test_paused_playlist_continues_with_the_missing_segments(self):
        self.server.default_rate = MIB
        job = self.add_playlist()
        process = self.start("run", job["id"], "--connections", "4")
        done = lambda: int(self.command("show", job["id"])["durable_bytes"])
        self.wait_for(lambda: done() > self.size // 5, "no saved segments")
        self.command("pause", job["id"])
        self.assertEqual(self.finish(process)["state"], "paused")
        saved, before = done(), sum(self.server.sent.values())
        self.server.default_rate = 0
        self.check_joined(self.command("run", job["id"], "--connections", "6"))
        self.assertLessEqual(sum(self.server.sent.values()) - before, self.size - saved + MIB // 2)

    def test_segment_trouble_is_retried_and_a_missing_one_is_reported(self):
        self.server.reject = lambda path, value, number: ((502,) if path == "/seg7.aac" and number <= 2 else None)
        self.check_joined(self.command("run", self.add_playlist()["id"], "--connections", "6"))
        Path(self.directory / "joined.m4a").unlink()
        self.state = self.directory / "other-state"
        job = self.add_playlist()
        del self.server.files["/seg9.aac"]
        self.assertIn("media_component_failed", self.command("run", job["id"], success=False).stderr)

    def test_large_segments_use_the_resumable_engine(self):
        body, tags = self.server.files["/seg0.aac"]
        self.server.files["/seg3.aac"] = (body * 24, tags)
        self.assertGreater(len(body) * 24, 8 * MIB)
        text = self.server.files["/list.m3u8"][0].decode().splitlines()
        at = text.index("seg3.aac") - 1
        length = float(text[at].removeprefix("#EXTINF:").rstrip(","))
        text[at] = f"#EXTINF:{length * 24},"
        self.server.files["/list.m3u8"] = ("\n".join([*text, ""]).encode(), ())
        view = self.command("run", self.add_playlist()["id"], "--connections", "6")
        self.assertEqual(view["state"], "completed")
        self.assertTrue(any(r and r != "bytes=0-0" for r in self.server.ranges["/seg3.aac"]), "fetched in ranges")


# The base class is only a harness here; do not run its tests a second time.
for _name in unittest.TestLoader().getTestCaseNames(AccelerationTests):
    setattr(SegmentTests, _name, None)

if __name__ == "__main__":
    unittest.main()
