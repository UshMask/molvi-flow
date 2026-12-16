"""Generate a per-user Windows Installer package from a verified staging tree."""
from pathlib import Path
import argparse
import hashlib
import re
import uuid
import xml.etree.ElementTree as ET

UPGRADE = 'B1160A20-F033-49A7-87EE-8B38863FC2E2'


def build(source, version, output, test_id=None):
    if test_id and not re.fullmatch('[a-f0-9]{12}', test_id):
        raise ValueError('Invalid test id')
    if not re.fullmatch(r'\d+\.\d+\.\d+', version):
        raise ValueError('Invalid version')
    title = 'Molvi Flow' if not test_id else 'Molvi Test ' + test_id
    folder = 'Molviflow' if not test_id else 'Molvi-Test-' + test_id
    upgrade = UPGRADE if not test_id else str(uuid.uuid5(uuid.UUID(UPGRADE), test_id))
    registry = 'Software\\UshMask\\' + folder + '\\Installer'
    wix = ET.Element('Wix', xmlns='http://wixtoolset.org/schemas/v4/wxs')
    tag = ET.SubElement
    package = tag(wix, 'Package', Name=title, Manufacturer='UshMask', Version=version,
                  UpgradeCode=upgrade, ProductCode=str(uuid.uuid5(uuid.UUID(upgrade), version)),
                  Scope='perUser', InstallerVersion='500',
                  Language='1049', Codepage='1251', Compressed='yes')
    tag(package, 'MajorUpgrade', Schedule='afterInstallInitialize',
        DowngradeErrorMessage='Уже установлена более новая версия Molvi Flow.')
    tag(package, 'MediaTemplate', EmbedCab='yes', CompressionLevel='medium')
    icon = Path(__file__).resolve().parents[2] / 'crates/molvi-desktop/assets/molvi-flow.ico'
    tag(package, 'Icon', Id='AppIcon.ico', SourceFile=str(icon))
    tag(package, 'Property', Id='ARPPRODUCTICON', Value='AppIcon.ico')
    tag(package, 'Property', Id='LIMITUI', Value='1')
    tag(package, 'Property', Id='ARPNOMODIFY', Value='1')
    tag(package, 'Property', Id='MSIRESTARTMANAGERCONTROL', Value='Disable')
    tag(package, 'Launch', Condition='Installed OR VersionNT64',
        Message='Нужна 64-разрядная версия Windows.')
    for i, dll in enumerate(['MSVCP140.dll', 'MSVCP140_1.dll', 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll']):
        prop = tag(package, 'Property', Id=f'VC_DLL_{i}')
        search = tag(prop, 'DirectorySearch', Id=f'VCDir{i}', Path='[System64Folder]', Depth='0')
        tag(search, 'FileSearch', Id=f'VCLib{i}', Name=dll)
    tag(package, 'Launch', Condition='Installed OR (VC_DLL_0 AND VC_DLL_1 AND VC_DLL_2 AND VC_DLL_3)',
        Message='Сначала установите Microsoft Visual C++ x64 с https://aka.ms/vc14/vc_redist.x64.exe')
    if not test_id:
        legacy = tag(package, 'Property', Id='NSIS_INSTALL')
        tag(legacy, 'RegistrySearch', Id='LegacySetup', Root='HKCU', Type='raw',
            Key=r'Software\Microsoft\Windows\CurrentVersion\Uninstall\Molviflow',
            Name='UninstallString', Bitness='always64')
        tag(package, 'Launch', Condition='Installed OR NOT NSIS_INSTALL',
            Message='Сначала удалите предыдущую установку Molvi Flow в параметрах Windows. Настройки и модели сохранятся.')
    local = tag(package, 'StandardDirectory', Id='LocalAppDataFolder')
    apps = tag(local, 'Directory', Id='UserPrograms', Name='Programs')
    app = tag(apps, 'Directory', Id='AppDir', Name=folder)
    menu = tag(package, 'StandardDirectory', Id='ProgramMenuFolder')
    feature = tag(package, 'Feature', Id='Main', Title=title, Level='1')
    folders = {Path('.'): app}

    def component(parent, key):
        # A per-user registry key path avoids MSI self-repair when the signed
        # in-app updater replaces the executable.
        item = tag(parent, 'Component', Id='C' + key, Guid=str(uuid.uuid5(uuid.UUID(upgrade), key)))
        tag(item, 'RegistryValue', Root='HKCU', Key=registry, Name=key,
            Type='string', Value=version, KeyPath='yes')
        tag(feature, 'ComponentRef', Id=item.get('Id'))
        return item

    for path in sorted(source.rglob('*')):
        rel = path.relative_to(source)
        key = hashlib.sha256(rel.as_posix().lower().encode()).hexdigest()[:24]
        if path.is_dir():
            folders[rel] = tag(folders[rel.parent], 'Directory', Id='D' + key, Name=path.name)
        else:
            item = component(folders[rel.parent], key)
            # Adopt older unversioned portable files, including modified
            # documentation, without removing any other files in this folder.
            tag(item, 'RemoveFile', Id='Old' + key, Name=path.name, On='install')
            tag(item, 'File', Id='F' + key, Source=str(path), KeyPath='no')

    shell = component(menu, 'StartMenu')
    tag(shell, 'Shortcut', Id='StartMenuLink', Name=title, WorkingDirectory='AppDir',
        Target='[AppDir]molvi-desktop.exe')
    for directory in folders.values():
        tag(shell, 'RemoveFolder', Id='Empty' + directory.get('Id'),
            Directory=directory.get('Id'), On='uninstall')
    ET.indent(wix)
    ET.ElementTree(wix).write(output, encoding='utf-8', xml_declaration=True)


if __name__ == '__main__':
    args = argparse.ArgumentParser()
    args.add_argument('source', type=Path)
    args.add_argument('version')
    args.add_argument('output', type=Path)
    args.add_argument('--test-id')
    build(**vars(args.parse_args()))
