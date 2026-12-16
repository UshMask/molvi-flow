"""Inspect a source tree without printing the contents of sensitive files.

By default scan files known to Git. Use --include-untracked when preparing a
local candidate. --snapshot writes a new source-only directory, never .git.
Run Gitleaks separately to check credentials and the complete Git history.
"""
import argparse
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
REQUIRED = {
    "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md", "PRIVACY.md",
    "SECURITY.md", "docs/MODELS.md", "docs/architecture/DEPENDENCY_LICENSES.md",
    "licenses/Slint-Royalty-free-2.0.md", "Cargo.toml", "Cargo.lock",
    "licenses/taffy-0.10.1/LICENSE.md", "licenses/rspolib-0.1.2/LICENSE",
    "scripts/windows_notices.py",
}
PRIVATE_DIRS = {".git", ".gradle", ".venv", "__pycache__", "dist", "target", "target-lite"}
FORBIDDEN = re.compile(
    r"\.(?:key|pem|dpapi|pfx|p12|pk8|der|jks|keystore|log|dmp|dump|part|pyc|pdb|exe|dll|msi|apk|aab"
    r"|wav|pcm|flac|mp3|m4a|ogg|webm|onnx(?:\.data)?|gguf|safetensors|tflite"
    r"|(?:db|sqlite3?)(?:-.*)?|zip|7z|rar|tar(?:\.gz)?|tgz)$"
)
HOME = re.compile(rb"(?i)(?:[a-z]:[\\/]+users[\\/]+|/(?:home|users)/)[^\\/\s<>$%{}]+[\\/]")
PRIVATE_KEY = re.compile(rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----")


def reject_path(filename):
    path = PurePosixPath(filename.casefold())
    if path.is_absolute() or ".." in path.parts or "\\" in filename or ":" in filename:
        return "unsafe path"
    if set(path.parts) & PRIVATE_DIRS or path.parts[0].startswith("target-"):
        return "build or private directory"
    if path.is_relative_to("docs/audit/shots"):
        return "legacy desktop captures"
    if path.parts[0] == "android" and ("build" in path.parts or path.name == "local.properties"):
        return "local Android files"
    if (path.name == ".env" or path.name.startswith(".env.")) and path.name not in (
        ".env.example", ".env.sample"
    ):
        return "environment file"
    if FORBIDDEN.search(path.name) or path.name in {"id_rsa", "id_ed25519", "id_ecdsa"}:
        return "private file, archive, media or build product"
    return None


def inspect_bytes(data):
    if HOME.search(data):
        return "personal absolute path"
    if PRIVATE_KEY.search(data):
        return "private key material"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--include-untracked", action="store_true")
    parser.add_argument("--snapshot", type=Path, help="new directory under target/qa")
    options = parser.parse_args()
    args = ["git", "ls-files", "-z", "--cached"]
    if options.include_untracked:
        args += ["--others", "--exclude-standard"]
    names = subprocess.check_output(args, cwd=ROOT).decode().split("\0")
    issues = []
    accepted = {}
    for name in filter(None, names):
        source = ROOT / name
        if source.is_symlink() or source.resolve() != source:
            issues.append((name, "link or redirected path"))
            continue
        if not source.exists():  # unstaged deletion in the working tree
            continue
        reason = reject_path(name)
        if reason or not source.is_file():
            issues.append((name, reason or "not a regular file"))
            continue
        data = source.read_bytes()
        reason = inspect_bytes(data)
        if reason:
            issues.append((name, reason))
        else:
            accepted[name] = data
    issues.extend((name, "required file missing") for name in sorted(REQUIRED - accepted.keys()))
    if issues:
        for name, reason in issues:
            print(f"{reason}: {ascii(name)}", file=sys.stderr)
        return 1
    if options.snapshot:
        destination = options.snapshot.resolve()
        if not destination.is_relative_to(ROOT / "target" / "qa"):
            parser.error("Choose a new directory within target/qa")
        destination.mkdir(parents=True, exist_ok=False)
        for name, data in accepted.items():
            output = destination / name
            output.parent.mkdir(exist_ok=True, parents=True)
            with output.open("xb") as stream:
                stream.write(data)
    print(f"Checked {len(accepted)} source files")
    return 0


if __name__ == "__main__":
    sys.exit(main())
