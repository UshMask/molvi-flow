"""Assemble the desktop runtime license appendix using locked Cargo archives."""
import argparse
import hashlib
import io
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
# Upstream monorepos occasionally omit root license texts from the published crate.
APACHE = {
    "dasp_sample-0.11.0", "accesskit-0.24.1", "accesskit_winit-0.33.2",
    "accesskit_windows-0.34.0", "accesskit_consumer-0.38.0",
    "lyon_algorithms-1.0.22", "lyon_path-1.0.19", "lyon_geom-1.0.20", "lyon_extra-1.1.0",
}
SUPPLEMENTS = {
    "taffy-0.10.1": "licenses/taffy-0.10.1/LICENSE.md",
    "rspolib-0.1.2": "licenses/rspolib-0.1.2/LICENSE",
}


def runtime_graph():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))
    packages = {(p["name"], p["version"]): p for p in lock["package"]}
    lines = subprocess.check_output([
        "cargo", "tree", "--locked", "--offline", "--target", TARGET,
        "-p", "molvi-desktop", "--edges", "normal", "--prefix", "none",
        "--format", "{p}",
    ], cwd=ROOT, encoding="utf-8")
    graph = {}
    for line in lines.splitlines():
        name, version, *_ = line.split()
        pkg = packages[name, version.removeprefix("v")]
        if name in {"molvi-core", "molvi-desktop"} and "source" not in pkg:
            continue
        if pkg.get("source") != REGISTRY:
            raise ValueError(f"Review non-registry package {name}")
        graph[f"{name}-{pkg['version']}"] = pkg["checksum"]
    if not graph:
        raise ValueError("Empty dependency graph")
    return graph


def is_notice(path):
    if path.parts[0] == "LICENSES":
        return path.name in {"LicenseRef-Slint-Royalty-free-2.0.md", "MIT.txt", "Apache-2.0.txt"}
    return bool(re.match(r"^(licen[cs]e|copying|copyright|notice|unlicense|patents)([-_.]|$)",
                         path.name, re.I))


def archive_info(package, checksum, cache):
    for path in cache.glob(f"*/{package}.crate"):
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() == checksum:
            break
    else:
        raise ValueError(f"Missing archive or Cargo.lock checksum mismatch: {package}")
    texts = {}
    license_id = None
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as crate:
        for member in crate:
            if not member.isfile():
                continue
            path = PurePosixPath(member.name).relative_to(package)
            if str(path) == "Cargo.toml":
                license_id = tomllib.load(crate.extractfile(member))["package"]["license"]
            elif is_notice(path):
                texts[str(path)] = crate.extractfile(member).read().decode("utf-8-sig")
    if not license_id:
        raise ValueError(f"Missing license declaration: {package}")
    return license_id, texts


def build():
    cache = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/cache"
    graph = runtime_graph()
    index, bodies = [], {}
    for package, checksum in sorted(graph.items()):
        license_id, texts = archive_info(package, checksum, cache)
        if package in APACHE and "Apache-2.0" in license_id:
            texts["Apache-2.0 (standard text)"] = (ROOT / "LICENSE-APACHE").read_text("utf-8")
        elif package == "clipboard-win-5.4.3" and license_id == "BSL-1.0":
            source = "error-code-3.4.0"
            texts["BSL-1.0 (standard text)"] = archive_info(source, graph[source], cache)[1]["LICENSE"]
        elif package in SUPPLEMENTS:
            path = SUPPLEMENTS[package]
            texts[path] = (ROOT / path).read_text("utf-8")
        if not any(k.lower().startswith(("licen", "copying", "unlicense", "apache-", "bsl-"))
                   for k in texts):
            raise ValueError(f"Review missing license text: {package} ({license_id})")
        index.append(f"\n{package} | {license_id}")
        for path, body in sorted(texts.items()):
            body = body.replace("\r\n", "\n").strip()
            if not body:
                raise ValueError(f"Empty notice: {package}/{path}")
            ref = bodies.setdefault(body, len(bodies) + 1)
            index.append(f"  [{ref}] {path}")
    title = f"Molvi Flow | Windows x64 | {len(graph)} registry packages"
    sections = [title, "Cargo normal dependency graph. Identical texts appear once.", *index]
    sections.extend(f"\n========== [{ref}] ==========\n{body}" for body, ref in bodies.items())
    print(f"{len(graph)} checked registry archives, {len(bodies)} unique texts")
    return "\n".join(sections) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.write_text(build(), encoding="utf-8", newline="\n")
