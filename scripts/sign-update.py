"""Prepare a signed Windows x64 update locally. Requires Python 3.10+ and cryptography."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

MAX_SIZE = 128 * 1024 * 1024
REPO = Path(__file__).resolve().parents[1]


def version_check(value: str) -> str:
    parts = value.split(".")
    if len(parts) != 3 or any(
        not re.fullmatch(r"0|[1-9][0-9]{0,9}", part) or int(part) > 0xFFFFFFFF
        for part in parts
    ):
        raise ValueError("Expected three unsigned 32-bit components, e.g. 0.1.1")
    return value


def public_hex(key: Ed25519PrivateKey) -> str:
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    ).hex()


def generate(path: Path) -> None:
    path = path.expanduser().resolve()
    if path.is_relative_to(REPO) or any((root / ".git").exists() for root in path.parents):
        raise ValueError("Choose a private key path outside the repository")
    if not path.parent.is_dir():
        raise ValueError("Create a private directory before generating a signing key")
    key = Ed25519PrivateKey.generate()
    secret = key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )
    if path.suffix.lower() == ".dpapi":
        import win32crypt
        secret = win32crypt.CryptProtectData(secret, "Molvi Flow updates", None, None, None, 1)
    # Create exclusively. Windows inherits the access list of the private
    # directory; on POSIX the file has owner read/write permissions only.
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(path, flags, 0o600), "wb") as stream:
        stream.write(secret)
        stream.flush()
        os.fsync(stream.fileno())
    print(public_hex(key))


def load_key(path: Path) -> Ed25519PrivateKey:
    with path.expanduser().open("rb") as stream:
        data = stream.read(16385)
    if len(data) > 16384:
        raise ValueError("Unexpected signing key size")
    if path.suffix.lower() == ".dpapi":
        import win32crypt
        _, data = win32crypt.CryptUnprotectData(data, None, None, None, 1)
    key = serialization.load_pem_private_key(data, password=None)
    if not isinstance(key, Ed25519PrivateKey):
        raise ValueError("Expected a PKCS#8 Ed25519 private key")
    return key


def stage_update(key: Ed25519PrivateKey, version: str, payload: bytes, out: Path) -> Path:
    version = version_check(version)
    if len(payload) > MAX_SIZE or not payload.startswith(b"MZ"):
        raise ValueError("Expected a Windows executable, maximum size 128 MiB")
    digest = hashlib.sha256(payload).hexdigest()
    message = (
        f"molviflow-windows-x64-v1\n{version}\n{len(payload)}\n{digest}\n"
    ).encode("utf-8")
    manifest = {
        "version": version,
        "size": len(payload),
        "sha256": digest,
        "signature": key.sign(message).hex(),
    }
    out.mkdir(parents=True, exist_ok=True)
    exe = out / f"molvi-desktop-{version}.exe"
    # Versioned binaries are immutable. Retry after an interrupted manifest
    # update only when the complete original bytes are present.
    try:
        with exe.open("xb") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
    except FileExistsError:
        if exe.is_symlink() or exe.stat().st_size != len(payload) or exe.read_bytes() != payload:
            raise ValueError("Version already exists with different bytes. Increase the version.")
    latest = out / "latest.json"
    temp = tempfile.NamedTemporaryFile(dir=out, suffix=".tmp", delete=False)
    try:
        with temp:
            temp.write((json.dumps(manifest, indent=2) + "\n").encode("utf-8"))
            temp.flush()
            os.fsync(temp.fileno())
        os.replace(temp.name, latest)
    finally:
        Path(temp.name).unlink(missing_ok=True)
    return latest


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--generate-key", type=Path, metavar="NEW_PRIVATE_KEY")
    mode.add_argument("--key", type=Path, metavar="PRIVATE_KEY")
    parser.add_argument("--version")
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.generate_key:
        if any(value is not None for value in (args.version, args.exe, args.out)):
            parser.error("--generate-key takes no release arguments")
        generate(args.generate_key)
        return
    if not args.version or not args.exe or not args.out:
        parser.error("--key requires --version, --exe and --out")
    if args.key.expanduser().resolve().is_relative_to(args.out.resolve()):
        raise ValueError("The update channel must never contain the private key")
    version = version_check(args.version)
    key = load_key(args.key)
    with args.exe.open("rb") as stream:
        payload = stream.read(MAX_SIZE + 1)
    print(stage_update(key, version, payload, args.out))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError) as error:
        print(f"Update signing failed: {error}", file=sys.stderr)
        sys.exit(1)
