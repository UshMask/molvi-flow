"""Download isolated official tools with TLS verification and checksum validation.

No global installation, no SDK license acceptance, no executable install hooks.
Python's OpenSSL also works on Windows hosts without usable Schannel credentials.
"""
from pathlib import Path
import hashlib
import shutil
import urllib.request
import xml.etree.ElementTree as ET
import zipfile
import argparse
import io
from xml.dom import minidom

ROOT = Path(__file__).resolve().parent.parent
TOOLS = ROOT / "target" / "android-tools"
TOOLS.mkdir(parents=True, exist_ok=True)


def fetch(url, destination):
    print(f"Downloading {url}", flush=True)
    with urllib.request.urlopen(url, timeout=90) as response, destination.open("wb") as output:
        shutil.copyfileobj(response, output, 256 * 1024)


def verified_archive(url, name, expected, algorithm="sha256"):
    destination = TOOLS / name
    if destination.exists():
        with destination.open("rb") as source:
            actual = hashlib.file_digest(source, algorithm).hexdigest()
        if actual == expected:
            return destination
        raise RuntimeError(f"Checksum mismatch for existing {destination}")
    partial = destination.with_suffix(destination.suffix + ".part")
    fetch(url, partial)
    with partial.open("rb") as source:
        actual = hashlib.file_digest(source, algorithm).hexdigest()
    if actual != expected:
        raise RuntimeError(f"Checksum mismatch: {url}")
    # Both fixed paths are verified inside our isolated tools directory.
    assert partial.parent.resolve() == TOOLS.resolve() == destination.parent.resolve()
    partial.replace(destination)
    return destination


def extract(archive, target):
    target.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive) as bundle:
        for member in bundle.infolist():
            if not (target / member.filename).resolve().is_relative_to(target.resolve()):
                raise RuntimeError("Archive contains an unsafe path")
        bundle.extractall(target)


def install_sdk_packages():
    """SDK archive installation equivalent to sdkmanager, after explicit acceptance.

    Uses Google's original archive checksums, metadata and license text. Does not
    weaken HTTPS or change Java trust stores when sdkmanager cannot use the host TLS.
    """
    with urllib.request.urlopen("https://dl.google.com/android/repository/repository2-1.xml", timeout=60) as response:
        payload = response.read()
    repository = ET.fromstring(payload)
    document = minidom.parseString(payload)
    sdk = TOOLS / "sdk"
    for package_id, relative in [
        ("platform-tools", "platform-tools"),
        ("platforms;android-35", "platforms/android-35"),
        ("build-tools;35.0.0", "build-tools/35.0.0"),
    ]:
        package = next(p for p in repository.findall("remotePackage") if p.get("path") == package_id)
        destination = sdk / relative
        if (destination / "package.xml").exists():
            print(f"Installed: {package_id}", flush=True)
            continue
        archives = package.findall("archives/archive")
        archive = next(a for a in archives if a.findtext("host-os") in ("windows", None))
        suffix = archive.findtext("complete/url")
        checksum = archive.find("complete/checksum")
        name = "sdk-" + relative.replace("/", "-") + ".zip"
        bundle = verified_archive("https://dl.google.com/android/repository/" + suffix, name, checksum.text, checksum.get("type", "sha1"))
        unpacked = TOOLS / (name + "-extracted")
        extract(bundle, unpacked)
        roots = list(unpacked.iterdir())
        if len(roots) != 1 or not roots[0].is_dir():
            raise RuntimeError(f"Unexpected SDK archive structure: {name}")
        destination.mkdir(parents=True, exist_ok=True)
        shutil.copytree(roots[0], destination, dirs_exist_ok=True)
        # Retain the authoritative type-details/revision/dependencies with their
        # original namespace declarations; convert remotePackage to localPackage.
        local_document = minidom.Document()
        root = local_document.createElement("common:repository")
        for attr in document.documentElement.attributes.values():
            if attr.name.startswith("xmlns"):
                root.setAttribute(attr.name, attr.value)
        root.setAttribute("xmlns:common", "http://schemas.android.com/repository/android/common/01")
        local_document.appendChild(root)
        original = next(p for p in document.getElementsByTagName("remotePackage") if p.getAttribute("path") == package_id)
        local = local_document.importNode(original, deep=True)
        local = local_document.renameNode(local, None, "localPackage")
        for child in list(local.childNodes):
            if child.nodeType == child.ELEMENT_NODE and child.tagName in ("archives", "channelRef", "obsolete"):
                local.removeChild(child)
        license_id = package.find("uses-license").get("ref")
        license_node = next(n for n in document.getElementsByTagName("license") if n.getAttribute("id") == license_id)
        root.appendChild(local_document.importNode(license_node, deep=True))
        root.appendChild(local)
        (destination / "package.xml").write_text(local_document.toxml(), encoding="utf-8")
        # Android's License.getLicenseHash() is SHA-1 of trimmed UTF-8 text.
        license_text = next(n for n in repository.findall("license") if n.get("id") == license_id).text.strip()
        license_hash = hashlib.sha1(license_text.encode("utf-8")).hexdigest()
        licenses = sdk / "licenses"
        licenses.mkdir(exist_ok=True)
        accepted = licenses / license_id
        previous = accepted.read_text(encoding="utf-8") if accepted.exists() else ""
        if license_hash not in previous.splitlines():
            accepted.write_text(previous.rstrip() + "\n" + license_hash + "\n", encoding="utf-8")
        print(f"Installed verified {package_id}; accepted {license_id} {license_hash}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--accept-android-licenses", action="store_true", help="Explicitly accept Google's Android SDK license terms and install SDK packages")
    options = parser.parse_args()
    gradle_url = "https://downloads.gradle.org/distributions/gradle-8.11.1-bin.zip"
    if not (TOOLS / "gradle-8.11.1/bin/gradle.bat").exists():
        with urllib.request.urlopen(gradle_url + ".sha256", timeout=60) as response:
            sha = response.read().decode().strip()
        if len(sha) != 64 or any(c not in "0123456789abcdef" for c in sha):
            raise RuntimeError("Invalid official Gradle checksum")
        archive = verified_archive(gradle_url, "gradle.zip", sha)
        extract(archive, TOOLS)
    sdk = TOOLS / "sdk/cmdline-tools/latest"
    if not (sdk / "bin/sdkmanager.bat").exists():
        with urllib.request.urlopen("https://dl.google.com/android/repository/repository2-1.xml", timeout=60) as response:
            repository = ET.fromstring(response.read())
        package = next(p for p in repository.findall("remotePackage") if p.get("path") == "cmdline-tools;19.0")
        archive = next(a for a in package.findall("archives/archive") if a.findtext("host-os") == "windows")
        url = "https://dl.google.com/android/repository/" + archive.findtext("complete/url")
        bundle = verified_archive(url, "cmdline-tools.zip", archive.findtext("complete/checksum"), "sha1")
        temporary = TOOLS / "cmdline-extracted"
        extract(bundle, temporary)
        shutil.copytree(temporary / "cmdline-tools", sdk, dirs_exist_ok=True)
    print(f"Verified tools ready: {TOOLS}", flush=True)
    if options.accept_android_licenses:
        install_sdk_packages()


if __name__ == "__main__":
    main()
