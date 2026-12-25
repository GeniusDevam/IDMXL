"""Operator-only release steps: the signing key, one version number, and the signed description.

The shipped app never uses this file. It only holds the public key, in
crates/engine/release.json. scripts/release.ps1 calls these steps in order.
"""
import argparse
import base64
import ctypes
import ctypes.wintypes
import getpass
import hashlib
import json
from pathlib import Path
import re
import time

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

ROOT = Path(__file__).resolve().parent.parent
AUTHORITY = ROOT / "crates/engine/release.json"
DEFAULT_KEY = Path.home() / ".idmxl/release-signing-key.bin"
VALID_DAYS = 365
RAW = (serialization.Encoding.Raw, serialization.PublicFormat.Raw)


class Blob(ctypes.Structure):
    _fields_ = [("size", ctypes.wintypes.DWORD), ("data", ctypes.POINTER(ctypes.c_char))]


def windows_protection(data, unprotect=False):
    """Tie the key file to this Windows account, so a copied file is useless."""
    source = Blob(len(data), ctypes.cast(ctypes.create_string_buffer(data, len(data)), ctypes.POINTER(ctypes.c_char)))
    result = Blob()
    call = ctypes.windll.crypt32.CryptUnprotectData if unprotect else ctypes.windll.crypt32.CryptProtectData
    if not call(ctypes.byref(source), None, None, None, None, 1, ctypes.byref(result)):
        raise SystemExit("Windows could not open the signing key. It only opens for the account that made it.")
    try:
        return ctypes.string_at(result.data, result.size)
    finally:
        ctypes.windll.kernel32.LocalFree(result.data)


def load_key(path):
    if not path.is_file():
        raise SystemExit(f"There is no signing key at {path}. Restore its backup, or see docs/UPDATES.md.")
    return Ed25519PrivateKey.from_private_bytes(windows_protection(path.read_bytes(), unprotect=True))


def store_key(key, path):
    path.parent.mkdir(parents=True, exist_ok=True)
    raw = key.private_bytes(serialization.Encoding.Raw, serialization.PrivateFormat.Raw, serialization.NoEncryption())
    with path.open("xb") as stream:
        stream.write(windows_protection(raw))


def public_text(key):
    return base64.b64encode(key.public_key().public_bytes(*RAW)).decode()


def create_key(args):
    if args.key.exists():
        raise SystemExit("A signing key is already there. Replacing it would cut off every installed copy.")
    key = Ed25519PrivateKey.generate()
    store_key(key, args.key)
    authority = {
        "endpoint": f"https://github.com/{args.repository}/releases/latest/download/stable.json",
        "artifact_origin": "https://github.com",
        "public_key": public_text(key),
        "channel": "stable",
    }
    AUTHORITY.write_text(json.dumps(authority, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(f"Created the signing key for this Windows account: {args.key}")


def backup_key(args):
    key = load_key(args.key)
    password = getpass.getpass("Choose a password for the backup: ").encode()
    if len(password) < 8 or getpass.getpass("Type it again: ").encode() != password:
        raise SystemExit("The passwords must match and have at least 8 characters.")
    with args.output.open("xb") as stream:
        stream.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                       serialization.BestAvailableEncryption(password)))
    print("Saved an encrypted backup. Keep it, and its password, somewhere other than this PC.")


def restore_key(args):
    key = serialization.load_pem_private_key(args.backup.read_bytes(), getpass.getpass("Backup password: ").encode())
    if not isinstance(key, Ed25519PrivateKey) or public_text(key) != json.loads(AUTHORITY.read_text("utf-8"))["public_key"]:
        raise SystemExit("This backup is not the key that installed copies trust.")
    store_key(key, args.key)
    print("Restored the signing key for this Windows account.")


def replace(path, pattern, version, count=1):
    # Bytes in, bytes out: line endings stay as they are.
    text = path.read_bytes().decode("utf-8")
    text, found = re.subn(pattern, lambda m: m.group(1) + version + m.group(2), text, count=count, flags=re.M)
    if found != count:
        raise SystemExit(f"Could not find the version in {path.relative_to(ROOT)}.")
    path.write_bytes(text.encode("utf-8"))


def set_version(args):
    desktop = ROOT / "apps/desktop"
    native = desktop / "src-tauri"
    toml = r'^(version = ")[^"]+(")'
    package = r'^(  "version": ")[^"]+(")'
    replace(ROOT / "Cargo.toml", toml, args.version)
    replace(native / "Cargo.toml", toml, args.version)
    replace(native / "tauri.conf.json", package, args.version)
    replace(desktop / "package.json", package, args.version)
    replace(desktop / "package-lock.json", package, args.version)
    replace(desktop / "package-lock.json", r'(^    "": \{\s+"name": "[^"]+",\s+"version": ")[^"]+(")', args.version)
    for lock, names in ((ROOT / "Cargo.lock", ("idmxl-cli", "idmxl-engine")),
                        (native / "Cargo.lock", ("idmxl-desktop", "idmxl-engine"))):
        for name in names:
            replace(lock, rf'(^name = "{name}"\r?\nversion = ")[^"]+(")', args.version)
    print(f"Every version number is now {args.version}.")


def sign(args):
    key = load_key(args.key)
    authority = json.loads(args.authority.read_text("utf-8"))
    if public_text(key) != authority["public_key"]:
        raise SystemExit("This key is not the one installed copies trust.")
    notes = args.notes_file.read_text("utf-8-sig").strip()
    if not notes or len(notes.encode()) > 8192:
        raise SystemExit("Write between 1 and 8,192 bytes of release notes.")
    issued = args.issued or int(time.time() * 1000)
    data = args.installer.read_bytes()
    manifest = {
        "product": "dev.idmxl.desktop",
        "channel": authority["channel"],
        "target": "windows-x86_64",
        "version": args.version,
        # Seconds keep rising, including when the same version is signed again.
        "sequence": issued // 1000,
        "issued": issued,
        "expires": issued + VALID_DAYS * 86_400_000,
        "url": args.url,
        "sha256": hashlib.sha256(data).hexdigest(),
        "size": len(data),
        "notes": notes,
    }
    payload = json.dumps(manifest, ensure_ascii=False, separators=(",", ":")).encode()
    envelope = {"payload": base64.b64encode(payload).decode(), "signature": base64.b64encode(key.sign(payload)).decode()}
    args.output.write_text(json.dumps(envelope, separators=(",", ":")), encoding="utf-8")
    print(f"Signed {args.installer.name} as version {args.version}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--key", type=Path, default=DEFAULT_KEY)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("create-key", help="once per project: make the key and trust it in the app")
    command.add_argument("--repository", required=True, help="GitHub owner/name that publishes releases")
    command.set_defaults(run=create_key)
    command = commands.add_parser("backup-key", help="save a password-protected copy to keep elsewhere")
    command.add_argument("output", type=Path)
    command.set_defaults(run=backup_key)
    command = commands.add_parser("restore-key", help="use a backup on a new PC or Windows account")
    command.add_argument("backup", type=Path)
    command.set_defaults(run=restore_key)
    command = commands.add_parser("set-version", help="write one version number everywhere it is needed")
    command.add_argument("version", type=lambda v: v if re.fullmatch(r"\d+\.\d+\.\d+", v) else parser.error("Use a version like 1.2.3."))
    command.set_defaults(run=set_version)
    command = commands.add_parser("sign", help="describe and sign one installer")
    command.add_argument("--installer", type=Path, required=True)
    command.add_argument("--version", required=True)
    command.add_argument("--url", required=True)
    command.add_argument("--notes-file", type=Path, required=True)
    command.add_argument("--output", type=Path, required=True)
    command.add_argument("--authority", type=Path, default=AUTHORITY)
    command.add_argument("--issued", type=int, help=argparse.SUPPRESS)
    command.set_defaults(run=sign)
    args = parser.parse_args()
    args.run(args)


if __name__ == "__main__":
    main()
