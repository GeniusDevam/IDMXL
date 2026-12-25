"""Updates from a private HTTPS server, and the installer step with stand-in programs.

Nothing here contacts the real release page, uses the real signing key or touches
an installed copy of IDMXL.
"""
import argparse
import contextlib
import datetime
import hashlib
import http.server
import importlib.util
import io
import ipaddress
import json
import os
from pathlib import Path
import re
import shutil
import ssl
import subprocess
import tempfile
import threading
import time
import unittest

import test_protocols
from test_transfers import ROOT

POWERSHELL = Path(os.environ.get("SystemRoot", "C:/Windows")) / "System32/WindowsPowerShell/v1.0/powershell.exe"
INSTALLER = bytes(range(256)) * 24_000  # 6 MiB
NOTES = "Faster downloads.\nSmaller fixes."


def release_module():
    spec = importlib.util.spec_from_file_location("idmxl_release", ROOT / "scripts/release.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@unittest.skipUnless(test_protocols.ENABLED, "Run scripts/test.ps1 -Protocols with tests/requirements.txt")
class UpdateDownloadTests(unittest.TestCase):
    def setUp(self):
        test_protocols.ProtocolTests.setUp(self)
        self.release = release_module()
        self.keys = self.directory / "key.bin"
        self.release.store_key(self.release.Ed25519PrivateKey.generate(), self.keys)
        self.files, self.requests, self.cut_after = {}, [], None
        self.origin = self.https_server()
        self.authority = self.directory / "release.json"
        self.authority.write_text(json.dumps({
            "endpoint": self.origin + "/latest/stable.json", "artifact_origin": self.origin,
            "public_key": self.release.public_text(self.release.load_key(self.keys)), "channel": "stable"}))
        self.files["/v99.0.0/setup.exe"] = INSTALLER
        self.publish()

    def tearDown(self):
        test_protocols.ProtocolTests.tearDown(self)

    def https_server(self):
        from cryptography import x509
        from cryptography.hazmat.primitives import hashes, serialization
        from cryptography.hazmat.primitives.asymmetric import rsa
        from cryptography.x509.oid import NameOID
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        now = datetime.datetime.now(datetime.timezone.utc)
        day = datetime.timedelta(days=1)
        cert = (x509.CertificateBuilder().subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "updates")]))
                .issuer_name(self.ca.subject).public_key(key.public_key()).serial_number(x509.random_serial_number())
                .not_valid_before(now - day).not_valid_after(now + day)
                .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]), critical=False)
                .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
                .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(self.key.public_key()), critical=False)
                .add_extension(self.crl_dp, critical=False).sign(self.key, hashes.SHA256()))
        chain, private = self.directory / "updates-cert.pem", self.directory / "updates-key.pem"
        chain.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
        private.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(chain, private)
        test = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def do_GET(self):
                asked = self.headers.get("Range")
                test.requests.append((self.path, asked))
                # GitHub answers the "latest" address with a redirect as well.
                if self.path == "/latest/stable.json":
                    self.send_response(302)
                    self.send_header("Location", "/v99.0.0/stable.json")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                data = test.files.get(self.path)
                if data is None:
                    self.send_error(404)
                    return
                start, end = 0, len(data) - 1
                if asked:
                    first, last = re.fullmatch(r"bytes=(\d+)-(\d*)", asked).groups()
                    start, end = int(first), min(end, int(last) if last else end)
                    self.send_response(206)
                    self.send_header("Content-Range", f"bytes {start}-{end}/{len(data)}")
                else:
                    self.send_response(200)
                self.send_header("ETag", '"' + hashlib.sha256(data).hexdigest()[:16] + '"')
                self.send_header("Accept-Ranges", "bytes")
                self.send_header("Content-Length", str(end - start + 1))
                self.end_headers()
                body = data[start:end + 1]
                if test.cut_after is not None and self.path.endswith(".exe") and start + len(body) > test.cut_after:
                    self.wfile.write(body[:max(0, test.cut_after - start)])
                    self.close_connection = True
                    return
                self.wfile.write(body)

        class Server(http.server.ThreadingHTTPServer):
            daemon_threads = True

            def finish_request(self, request, address):
                with contextlib.suppress(OSError):
                    with context.wrap_socket(request, server_side=True) as stream:
                        self.RequestHandlerClass(stream, address, self)

        server = Server(("127.0.0.1", 0), Handler)
        self.servers.append(server)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        return f"https://127.0.0.1:{server.server_port}"

    def publish(self, version="99.0.0", key=None, installer=INSTALLER, issued=None):
        (self.directory / "setup.exe").write_bytes(installer)
        (self.directory / "notes.md").write_text(NOTES, encoding="utf-8")
        with contextlib.redirect_stdout(io.StringIO()):
            self.release.sign(argparse.Namespace(
                key=key or self.keys, authority=self.authority, notes_file=self.directory / "notes.md", issued=issued,
                installer=self.directory / "setup.exe", version=version, url=self.origin + "/v99.0.0/setup.exe",
                output=self.directory / "stable.json"))
        self.files["/v99.0.0/stable.json"] = (self.directory / "stable.json").read_bytes()

    def engine(self, *arguments):
        env = dict(os.environ, IDMXL_TEST_CA=str(self.ca_path), IDMXL_TEST_CAPTURE_ORIGIN=self.origin,
                   IDMXL_TEST_RELEASE_CONFIG=self.authority.read_text())
        result = subprocess.run([os.environ["IDMXL_FAULT_EXE"], "--state-dir", str(self.state), *arguments],
                                env=env, capture_output=True, text=True, timeout=60)
        if result.returncode:
            return json.loads(result.stderr)["error"]
        return json.loads(result.stdout)

    def test_a_newer_version_is_found_downloaded_and_verified(self):
        found = self.engine("update-check")
        self.assertEqual((found["available"], found["version"], found["notes"], found["size"]),
                         (True, "99.0.0", NOTES, len(INSTALLER)))
        ready = self.engine("update-download", "99.0.0")
        self.assertEqual(Path(ready["installer"]).read_bytes(), INSTALLER)
        # Asking again uses the copy that is already here.
        before = len(self.requests)
        self.assertEqual(self.engine("update-download", "99.0.0"), ready)
        self.assertEqual(len(self.requests), before)
        # A copy that changed on disk is never handed to the installer step.
        with open(ready["installer"], "r+b") as stream:
            stream.write(b"changed")
        self.assertEqual(self.engine("update-download", "99.0.0"), ready)
        self.assertEqual(Path(ready["installer"]).read_bytes(), INSTALLER)

    def test_the_same_or_an_older_version_is_not_offered(self):
        current = json.loads((ROOT / "apps/desktop/package.json").read_text("utf-8"))["version"]
        for later, version in enumerate(("0.0.1", current)):
            # A second description needs a later second, or it looks like a forged copy.
            self.publish(version, issued=int(time.time() * 1000) + later * 2000)
            self.assertFalse(self.engine("update-check")["available"])
            self.assertEqual(self.engine("update-download", version), "update_selection_changed")
        self.assertFalse(any(path.endswith(".exe") for path, _ in self.requests))

    def test_an_interrupted_download_continues(self):
        self.engine("update-check")
        self.cut_after = 4 * 1024 * 1024
        self.assertEqual(self.engine("update-download", "99.0.0"), "update_download_interrupted")
        self.cut_after, seen = None, len(self.requests)
        self.assertIn("installer", self.engine("update-download", "99.0.0"))
        starts = [int(re.match(r"bytes=(\d+)", asked)[1]) for _, asked in self.requests[seen:] if asked]
        self.assertTrue(starts and min(start for start in starts if start) >= 1024 * 1024, starts)

    def test_only_the_projects_key_can_publish(self):
        stranger = self.directory / "stranger.bin"
        self.release.store_key(self.release.Ed25519PrivateKey.generate(), stranger)
        with self.assertRaises(SystemExit):
            self.publish(key=stranger)
        envelope = json.loads(self.files["/v99.0.0/stable.json"])
        envelope["signature"] = self.release.base64.b64encode(self.release.load_key(stranger).sign(
            self.release.base64.b64decode(envelope["payload"]))).decode()
        self.files["/v99.0.0/stable.json"] = json.dumps(envelope).encode()
        self.assertEqual(self.engine("update-check"), "invalid_update_signature")

    def test_a_replaced_installer_is_refused(self):
        self.engine("update-check")
        self.files["/v99.0.0/setup.exe"] = INSTALLER[:-1] + b"!"
        self.assertEqual(self.engine("update-download", "99.0.0"), "update_download_changed")
        self.assertEqual(list(self.state.glob("updates/**/IDMXL-setup.exe")), [])

    def test_an_unreachable_release_page_is_explained(self):
        self.files.clear()
        self.assertEqual(self.engine("update-check"), "update_server_unavailable")


STAND_IN = r"""
using System; using System.IO; using System.Reflection; using System.Threading;
[assembly: AssemblyInformationalVersion("VERSION")] [assembly: AssemblyFileVersion("VERSION.0")]
static class Program {
  static int Main(string[] a) {
    string here = AppDomain.CurrentDomain.BaseDirectory, line = Environment.CommandLine;
    if (a.Length > 0 && a[0] == "--version") { Console.WriteLine("idmxl VERSION"); return 0; }
    if (a.Length > 0 && a[0] == "--hold" || File.Exists(Path.Combine(here, "hang"))) { Thread.Sleep(60000); return 0; }
    int at = line.IndexOf("/D=");
    if (at < 0) { File.AppendAllText(Path.Combine(here, "opened.txt"), "VERSION\n"); return 0; }
    string target = line.Substring(at + 3), payload = Path.Combine(here, "payload");
    File.WriteAllText(Path.Combine(here, "arguments.txt"), string.Join(" ", a));
    foreach (string file in Directory.GetFiles(payload, "*", SearchOption.AllDirectories)) {
      string to = target + file.Substring(payload.Length);
      Directory.CreateDirectory(Path.GetDirectoryName(to)); File.Copy(file, to, true);
    }
    return File.Exists(Path.Combine(here, "fail")) ? 2 : 0;
  }
}
"""


@unittest.skipUnless(os.name == "nt", "Windows installer step")
class InstallStepTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        scratch = ROOT / ".test-output"
        scratch.mkdir(exist_ok=True)
        cls.programs = Path(tempfile.mkdtemp(dir=scratch, prefix="stand-in-"))
        cls.addClassCleanup(shutil.rmtree, cls.programs, True)
        lines = ["$ErrorActionPreference='Stop'"]
        for version in ("1.0.0", "2.0.0"):
            source = cls.programs / f"{version}.cs"
            source.write_text(STAND_IN.replace("VERSION", version), encoding="ascii")
            lines.append(f"Add-Type -TypeDefinition (Get-Content -LiteralPath '{source}' -Raw) -OutputType ConsoleApplication "
                         f"-OutputAssembly '{cls.programs / version}.exe'")
        # One process per program: both define the same class.
        for line in lines[1:]:
            subprocess.run([str(POWERSHELL), "-NoProfile", "-NonInteractive", "-Command", lines[0] + ";" + line],
                           check=True, capture_output=True, timeout=60)

    def setUp(self):
        # Spaces, as in "C:\Users\First Last".
        self.root = root = Path(tempfile.mkdtemp(dir=ROOT / ".test-output", prefix="install step "))
        self.addCleanup(self.remove, root)
        self.app, self.recovery, setup = root / "Programs/IDMXL", root / "recovery", root / "download"
        self.recovery.mkdir()
        for folder, version in ((self.app, "1.0.0"), (setup / "payload", "2.0.0")):
            (folder / "torrent").mkdir(parents=True)
            for name in ("idmxl.exe", "idmxl-desktop.exe", "torrent/idmxl-torrent.exe"):
                shutil.copy(self.programs / f"{version}.exe", folder / name)
            (folder / "notes.txt").write_text(version)
        (self.app / "video").mkdir()
        (self.app / "video/tool.exe").write_bytes(b"separately installed")
        self.setup = setup / "IDMXL-setup.exe"
        shutil.copy(self.programs / "2.0.0.exe", self.setup)
        # Every IDMXL download is marked as coming from the internet. Opened like a
        # double-clicked file, it would wait for somebody to answer a Windows prompt.
        Path(str(self.setup) + ":Zone.Identifier").write_bytes(b"[ZoneTransfer]\r\nZoneId=3\r\n")

    def install(self, *options, version="2.0.0", digest=None):
        # The limit also proves that nothing waits for somebody to click.
        result = subprocess.run(
            [str(POWERSHELL), "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File",
             str(ROOT / "scripts/install-update.ps1"), "-Installer", str(self.setup), "-InstalledDirectory", str(self.app),
             "-RecoveryDirectory", str(self.recovery), "-Version", version,
             "-Sha256", digest or hashlib.sha256(self.setup.read_bytes()).hexdigest(), *options],
            capture_output=True, text=True, timeout=150,
            # As inherited from a PowerShell 7 window, where these modules do not load.
            env=dict(os.environ, PSModulePath=str(self.foreign_modules())))
        for _ in range(300):  # The app is opened without waiting for it.
            if (self.app / "opened.txt").exists():
                break
            time.sleep(0.1)
        opened = (self.app / "opened.txt").read_text().split()
        return result.returncode, json.loads((self.recovery / "install-result.json").read_text("utf-8-sig")), opened

    @staticmethod
    def remove(folder):
        # The app that was just opened may need a moment to exit.
        for attempt in range(40):
            with contextlib.suppress(OSError):
                return shutil.rmtree(folder)
            time.sleep(0.25)
        shutil.rmtree(folder)

    def foreign_modules(self):
        module = self.root / "modules/Microsoft.PowerShell.Utility"
        module.mkdir(parents=True, exist_ok=True)
        (module / "Microsoft.PowerShell.Utility.psd1").write_text(
            "@{ModuleVersion='7.0.0.0';PowerShellVersion='7.0';CompatiblePSEditions=@('Core');FunctionsToExport=@();CmdletsToExport=@('Get-FileHash')}")
        return module.parent

    def versions(self):
        return {(self.app / name).read_bytes() == (self.programs / "2.0.0.exe").read_bytes()
                for name in ("idmxl.exe", "idmxl-desktop.exe", "torrent/idmxl-torrent.exe")}

    def test_the_new_version_replaces_the_old_one_and_opens(self):
        helper = subprocess.Popen([str(self.app / "torrent/idmxl-torrent.exe"), "--hold"])
        self.addCleanup(helper.kill)
        code, result, opened = self.install()
        self.assertEqual((code, result["status"], opened), (0, "installed", ["2.0.0"]), result)
        self.assertEqual(self.versions(), {True})
        self.assertIsNotNone(helper.poll(), "a leftover helper kept its file in use")
        self.assertIn("/S /UPDATE", (self.setup.parent / "arguments.txt").read_text())
        self.assertEqual((self.app / "video/tool.exe").read_bytes(), b"separately installed")
        self.assertFalse((self.recovery / "installed").exists())

    def test_a_failed_installation_puts_the_previous_version_back(self):
        (self.setup.parent / "fail").touch()
        code, result, opened = self.install()
        self.assertEqual((code, result["status"], result["previous_version_restored"], opened), (1, "failed", True, ["1.0.0"]), result)
        self.assertEqual(self.versions(), {False})
        self.assertEqual((self.app / "notes.txt").read_text(), "1.0.0")
        self.assertEqual((self.app / "video/tool.exe").read_bytes(), b"separately installed")

    def test_a_stuck_installer_does_not_leave_the_user_without_the_app(self):
        (self.setup.parent / "hang").touch()
        code, result, opened = self.install("-InstallerSeconds", "3")
        self.assertEqual((code, result["reason"], opened), (1, "The installer did not finish.", ["1.0.0"]), result)
        self.assertEqual(self.versions(), {False})

    def test_an_installer_with_the_wrong_version_is_undone(self):
        code, result, opened = self.install(version="3.0.0")
        self.assertEqual((code, result["status"], opened), (1, "failed", ["1.0.0"]), result)
        self.assertEqual(self.versions(), {False})

    def test_a_changed_installer_never_runs(self):
        code, result, opened = self.install(digest="0" * 64)
        self.assertEqual((code, result["reason"], opened), (1, "Installer changed.", ["1.0.0"]), result)
        self.assertFalse((self.setup.parent / "arguments.txt").exists())
        self.assertEqual(self.versions(), {False})


if __name__ == "__main__":
    unittest.main()
