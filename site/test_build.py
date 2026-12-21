"""Offline release checks. No request goes to the live channel."""
from pathlib import Path
import hashlib
import json
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

import build


class ChannelTest(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        root = Path(work.name)
        self.dest = root / 'out'
        self.archive = root / 'app.zip'
        self.manifest = root / 'distribution/latest.json'
        self.manifest.parent.mkdir()
        desktop = root / 'crates/molvi-desktop'
        (desktop / 'src').mkdir(parents=True)
        (desktop / 'ui/icons').mkdir(parents=True)
        (desktop / 'ui/icons/molvi-flow.png').write_bytes(b'icon')
        media = root / 'docs/media'
        media.mkdir(parents=True)
        for name in ['quick-mic','examples','quick-success','island','cover','home','words','history','tools','preferences']:
            (media / f'{name}.png').write_bytes(b'picture')
        (root / 'private.dpapi').write_bytes(b'never publish this')
        key = Ed25519PrivateKey.generate()
        public = key.public_key().public_bytes_raw().hex()
        (desktop / 'src/update-public.hex').write_text(public)
        payload = b'MZsample'
        digest = hashlib.sha256(payload).hexdigest()
        signature = key.sign(f'molviflow-windows-x64-v1\n2.0.1\n8\n{digest}\n'.encode())
        self.manifest.write_text(json.dumps(dict(version='2.0.1', size=8, sha256=digest, signature=signature.hex())))
        self.pack(payload)
        replace = patch.object(build, 'ROOT', root)
        replace.start()
        self.addCleanup(replace.stop)

    def pack(self, exe):
        with zipfile.ZipFile(self.archive, 'w') as archive:
            archive.writestr('MolviFlow-2.0.1-windows-x64/molvi-desktop.exe', exe)
            archive.writestr('MolviFlow-2.0.1-windows-x64/other.dll', b'excluded')

    def test_signed_exe_and_matching_download_links_only(self):
        build.build(self.dest, self.archive, False)
        self.assertEqual((self.dest/'updates/molvi-desktop-2.0.1.exe').read_bytes(), b'MZsample')
        html = (self.dest / 'index.html').read_text(encoding='utf-8')
        phone = (build.SITE / 'android-version.txt').read_text().strip()
        self.assertIn(f'/v{phone}/MolviFlow-{phone}-android.apk', html)
        self.assertIn(f'/v{phone}/SHA256SUMS.txt', html)
        self.assertNotIn('@ANDROID@', html)
        self.assertNotIn('@VERSION@', html)
        for screen in ['home', 'history', 'tools', 'words', 'preferences']:
            self.assertTrue((self.dest/'media'/f'{screen}.png').is_file())
        for ext in ['.zip', '-setup.msi', '-setup.msi.sha256']:
            self.assertIn(f'/v2.0.1/MolviFlow-2.0.1-windows-x64{ext}', html)
        self.assertFalse(any(f.suffix in {'.dpapi', '.dll'} for f in self.dest.rglob('*')))

    def test_preview_links_to_the_release_and_contains_no_updater(self):
        (build.ROOT / 'Cargo.toml').write_text('[workspace.package]\nversion = "9.9.9"')
        build.build(self.dest, None, True)
        html = (self.dest / 'index.html').read_text(encoding='utf-8')
        self.assertIn('/v2.0.1/MolviFlow-2.0.1-windows-x64-setup.msi', html)
        self.assertNotIn('9.9.9', html)
        self.assertFalse((self.dest / 'updates').exists())
        self.assertEqual(html.count('data-scene='), 3)
        self.assertNotIn('getUserMedia', (self.dest / 'demo.js').read_text(encoding='utf-8'))

    def test_dictation_guide_is_separate_and_linked_both_ways(self):
        for preview in (True, False):
            with self.subTest(preview=preview):
                dest = self.dest / ('preview' if preview else 'release')
                build.build(dest, None if preview else self.archive, preview)
                home = (dest / 'index.html').read_text(encoding='utf-8')
                self.assertIn('href="compare.html"', home)
                self.assertNotIn('id="compare"', home)
                guide = (dest / 'compare.html').read_text(encoding='utf-8')
                self.assertIn('href="index.html"', guide)
                self.assertIn('href="compare.css"', guide)
                self.assertTrue((dest / 'compare.css').is_file())

    def test_modified_binary_cannot_replace_the_live_app(self):
        self.pack(b'MZsamplE')
        with self.assertRaises(ValueError):
            build.build(self.dest, self.archive, False)
        self.assertFalse(self.dest.exists())

    def test_forged_hash_rejected_even_when_payload_matches(self):
        self.pack(b'MZsamplE')
        meta = json.loads(self.manifest.read_text())
        meta['sha256'] = hashlib.sha256(b'MZsamplE').hexdigest()
        self.manifest.write_text(json.dumps(meta))
        with self.assertRaises(InvalidSignature):
            build.build(self.dest, self.archive, False)
        self.assertFalse(self.dest.exists())


if __name__ == '__main__':
    unittest.main()
