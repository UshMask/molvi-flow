"""Exercise normal tray shutdown on a Windows desktop with disposable profiles."""
import argparse
import ctypes as ct
from ctypes import wintypes as w
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time


def tray_for(pid):
    user = ct.WinDLL('user32', use_last_error=True)
    find = user.FindWindowExW
    find.argtypes = [w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR]
    find.restype = w.HWND
    owner = w.DWORD()
    hwnd = None
    while True:
        hwnd = find(-3, hwnd, 'MolviflowTrayWindow', None)
        if not hwnd:
            return None
        user.GetWindowThreadProcessId(w.HWND(hwnd), ct.byref(owner))
        if owner.value == pid:
            return hwnd


def check(exe, base, mode):
    with tempfile.TemporaryDirectory(dir=base) as folder:
        profile = Path(folder) / 'Molviflow'
        profile.mkdir()
        if mode != 'wizard':
            db = sqlite3.connect(profile / 'molviflow.db')
            with db:
                db.execute('CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)')
                db.executemany('INSERT INTO settings VALUES(?, ?)', [
                    ('first_run_completed', '1'), ('show_island', '0'),
                    ('wake_word_enabled', '0')])
            db.close()
        env = dict(os.environ, APPDATA=folder, LOCALAPPDATA=folder, HOME=folder,
                   USERPROFILE=folder, TMP=folder, TEMP=folder)
        proc = subprocess.Popen([exe], cwd=exe.parent, env=env)
        try:
            deadline = time.monotonic() + 30
            while not tray_for(proc.pid):
                if proc.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(f'{mode}: no tray')
                time.sleep(.1)
            time.sleep(.5)
            for cmd in {'idle': [4], 'wizard': [4], 'settings': [2, 4], 'history': [3, 4]}[mode]:
                hwnd = tray_for(proc.pid)
                if not hwnd or not ct.windll.user32.PostMessageW(w.HWND(hwnd), 0x111, cmd, 0):
                    raise RuntimeError(f'{mode}: tray command failed')
                if cmd != 4:
                    time.sleep(.8)
            code = proc.wait(timeout=30)
            log = (profile / 'startup.log').read_text(encoding='utf-8')
            if code or 'PANIC:' in log or 'Slint event loop exited: Ok' not in log:
                raise RuntimeError(f'{mode}: exit {code & 0xffffffff:#x}, panic={"PANIC:" in log}')
            print(f'{mode}: clean exit', flush=True)
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('--repeat', type=int, default=1)
    args = parser.parse_args()
    base = Path(__file__).resolve().parents[1] / 'target' / 'qa' / time.strftime('%Y-%m-%d')
    base.mkdir(parents=True, exist_ok=True)
    for _ in range(args.repeat):
        for mode in ('idle', 'settings', 'history', 'wizard'):
            check(args.exe.resolve(strict=True), base, mode)
