"""Build the static site. Production deployment requires a verified release ZIP."""
from pathlib import Path
import argparse
import hashlib
import json
import re
import shutil
import zipfile

SITE = Path(__file__).resolve().parent
ROOT = SITE.parent
BASE = 'https://github.com/UshMask/molvi-flow/releases/download'


def build(dest, archive, preview):
    manifest = ROOT / 'distribution' / 'latest.json'
    if preview:
        import tomllib
        version = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version']
    else:
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

        meta = json.loads(manifest.read_bytes())
        version = meta['version']
        if not re.fullmatch(r'(?:0|[1-9][0-9]{0,9})(?:\.(?:0|[1-9][0-9]{0,9})){2}', version):
            raise ValueError('Invalid version')
        size, digest = meta['size'], meta['sha256']
        if not 2 <= size <= 128 * 1024**2:
            raise ValueError('Invalid EXE size')
        message = f'molviflow-windows-x64-v1\n{version}\n{size}\n{digest}\n'.encode()
        key = ROOT / 'crates/molvi-desktop/src/update-public.hex'
        public = Ed25519PublicKey.from_public_bytes(bytes.fromhex(key.read_text().strip()))
        public.verify(bytes.fromhex(meta['signature']), message)
        name = f'MolviFlow-{version}-windows-x64/molvi-desktop.exe'
        with zipfile.ZipFile(archive) as z:
            if z.namelist().count(name) != 1 or z.getinfo(name).file_size != size:
                raise ValueError('Incorrect or ambiguous Windows payload')
            exe = z.read(name)
        if not exe.startswith(b'MZ') or hashlib.sha256(exe).hexdigest() != digest:
            raise ValueError('Release payload differs from the signed manifest')
        updates = dest / 'updates'
        updates.mkdir(parents=True, exist_ok=True)
        (updates / f'molvi-desktop-{version}.exe').write_bytes(exe)
        shutil.copyfile(manifest, updates / 'latest.json')

    assets = dest / 'media'
    assets.mkdir(parents=True, exist_ok=True)
    for name in ['quick-mic','examples','quick-success','island','cover','home','words','history','tools','preferences']:
        if preview and name == 'cover' and not (ROOT / 'docs/media/cover.png').exists():
            continue
        shutil.copyfile(ROOT / f'docs/media/{name}.png', assets / f'{name}.png')
    shutil.copyfile(ROOT / 'crates/molvi-desktop/ui/icons/molvi-flow.png', dest / 'icon.png')
    for name in ['demo.js','style.css']:
        shutil.copyfile(SITE / name, dest / name)
    links = f'{BASE}/v{version}/MolviFlow-{version}-windows-x64'
    android = (SITE / 'android-version.txt').read_text(encoding='ascii').strip()
    if not re.fullmatch(r'[0-9]+[.][0-9]+[.][0-9]+', android):
        raise ValueError('Invalid Android release version')
    html = (SITE / 'index.html').read_text(encoding='utf-8').replace('@ANDROID@', android)
    (dest / 'index.html').write_text(html.replace('@VERSION@', version).replace('@BASE@', links), encoding='utf-8')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('destination', type=Path)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument('--zip', type=Path)
    group.add_argument('--preview', action='store_true')
    args = parser.parse_args()
    build(args.destination, args.zip, args.preview)
