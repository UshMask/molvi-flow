"""Regression tests for the publication guard, including forced Git additions."""
from pathlib import Path
import hashlib
import io
import runpy
import tarfile
import tempfile
import unittest

guard = runpy.run_path(str(Path(__file__).with_name("check-public.py")))
notices = runpy.run_path(str(Path(__file__).with_name("windows_notices.py")))


class WindowsNoticesTest(unittest.TestCase):
    def test_locked_texts_and_nested_credits(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            registry = cache / "registry"
            registry.mkdir()
            package = "example-1.0.0"
            archive = registry / (package + ".crate")
            with tarfile.open(archive, "w:gz") as tar:
                for name, text in {
                    "Cargo.toml": b'[package]\nlicense = "MIT"',
                    "LICENSE": b"Sample license",
                    "vendor/NOTICE.txt": b"Nested credit",
                    "src/noticeboard.rs": b"unrelated",
                }.items():
                    member = tarfile.TarInfo(package + "/" + name)
                    member.size = len(text)
                    tar.addfile(member, io.BytesIO(text))
            checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
            info = notices["archive_info"]
            self.assertEqual(info(package, checksum, cache), (
                "MIT", {"LICENSE": "Sample license", "vendor/NOTICE.txt": "Nested credit"},
            ))
            with self.assertRaisesRegex(ValueError, "checksum"):
                info(package, "0" * 64, cache)
            with self.assertRaisesRegex(ValueError, "Missing archive"):
                info("missing", checksum, cache)


class PublicTreeTest(unittest.TestCase):
    def test_private_artifacts(self):
        for name in (
            "TARGET/tmp/a", "target-lite/release/x", "dist/x", "target-ci/test",
            "android/local.properties", "android/phone/build/outputs/app.APK",
            "android/.gradle/cache", "vault/.env", ".env.production", "private.PEM",
            "private.pfx", "debug.jks", "model.onnx.data", "model.gguf", "model.ONNX",
            "sample.wav", "private/notes.db-wal", "profile.sqlite3-shm", "out.zip",
            "docs/audit/shots/example.png", "id_ed25519", "../escape", "/absolute",
        ):
            with self.subTest(name=name):
                self.assertIsNotNone(guard["reject_path"](name))

    def test_source_files(self):
        for name in (
            "android/build.gradle.kts", ".env.example", "Cargo.lock", "crates/app.ico",
            "docs/keys.md", "crates/molvi-core/src/target.rs",
        ):
            with self.subTest(name=name):
                self.assertIsNone(guard["reject_path"](name))

    def test_sensitive_content(self):
        for sep in (b"/", b"\\", b"\\\\"):
            path = sep.join([b"X:", b"Users", b"demo-person", b"Documents"])
            self.assertIsNotNone(guard["inspect_bytes"](path))
        self.assertIsNotNone(guard["inspect_bytes"](b"-----BEGIN " + b"PRIVATE KEY-----"))
        self.assertIsNone(guard["inspect_bytes"](b"%APPDATA%/Molviflow/models"))


if __name__ == "__main__":
    unittest.main()
