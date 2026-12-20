"""Windows native live viewer for RayNeo iO Renode emulator.

Runs either an official Strix OS OTA folder or a custom RayNeoOrange AP folder
natively on Windows (no WSL required), renders the 1080x220 stereo display in
waveguide green (or raw grayscale), and forwards crown click / long-press /
rotation events to Renode.
"""

import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import tkinter as tk
from tkinter import ttk

ROOT = Path(__file__).resolve().parents[1]
EMU = ROOT / 'emulator'
LOCAL = EMU / '.local'
CROWN_CLICK = 'gpio0 Pulse 1 false 120'


def pgm_to_green_ppm(pgm_bytes: bytes) -> bytes:
    """Convert binary P5 grayscale PGM to P6 RGB PPM with waveguide green tint."""
    # Parse P5 header: magic, width height, maxval (ignoring comments)
    idx = 0
    tokens = []
    n = len(pgm_bytes)
    while len(tokens) < 4 and idx < n:
        while idx < n and pgm_bytes[idx] in b' \t\r\n':
            idx += 1
        if idx < n and pgm_bytes[idx] == ord('#'):
            while idx < n and pgm_bytes[idx] != ord('\n'):
                idx += 1
            continue
        start = idx
        while idx < n and pgm_bytes[idx] not in b' \t\r\n':
            idx += 1
        tokens.append(pgm_bytes[start:idx])
    if len(tokens) < 4 or tokens[0] != b'P5':
        return pgm_bytes
    # Skip the single whitespace delimiter after maxval
    if idx < n and pgm_bytes[idx] in b' \t\r\n':
        idx += 1
    w, h = int(tokens[1]), int(tokens[2])
    gray = pgm_bytes[idx:idx + w * h]
    if len(gray) != w * h:
        return pgm_bytes
    rgb = bytearray(w * h * 3)
    rgb[0::3] = bytes(p >> 4 for p in gray)
    rgb[1::3] = gray
    rgb[2::3] = bytes(p >> 3 for p in gray)
    header = f'P6\n{w} {h}\n255\n'.encode('ascii')
    return header + bytes(rgb)


class LiveViewer:
    def __init__(self, window: tk.Tk, firmware: Path, resources: bool, fonts: Path | None, green: bool):
        self.window = window
        self.firmware = firmware.resolve()
        self.resources = resources
        self.fonts = fonts.resolve() if fonts else None
        self.green = green
        self.process = None
        self.image = None
        self.last_sig = None
        self.closing = False

        runs = LOCAL / 'runs'
        runs.mkdir(parents=True, exist_ok=True)
        self.run = Path(tempfile.mkdtemp(prefix=f'live-{self.firmware.name}-', dir=runs))
        self.machine = self.run / 'machine'

        window.title(f'RayNeoOrange 模拟器 · {self.firmware.name}')
        window.configure(bg='#121615')
        frame_w = 1080 if window.winfo_screenwidth() >= 1160 else 540
        self.scale = 1080 // frame_w
        window.geometry(f'{frame_w + 36}x{280 // self.scale + 130}')

        self.status = tk.StringVar(value=f'正在启动 {self.firmware.name} ...')
        ttk.Label(window, textvariable=self.status).pack(fill='x', padx=16, pady=(12, 8))

        self.screen = tk.Label(window, text='等待固件点亮屏幕...', bg='black', fg='#39d98a', borderwidth=0)
        self.screen.pack(fill='both', expand=True, padx=16)

        controls = ttk.Frame(window)
        controls.pack(fill='x', padx=16, pady=12)
        for label, action in (
            ('表冠短按 (空格)', lambda: self.send(CROWN_CLICK)),
            ('表冠长按 (L)', lambda: self.send('gpio0 Pulse 1 false 1200')),
            ('滚轮向上 (↑)', lambda: self.send('i2c0.ots Rotate -400')),
            ('滚轮向下 (↓)', lambda: self.send('i2c0.ots Rotate 400')),
            ('切换绿光/灰阶 (G)', self.toggle_green),
            ('打开日志目录', lambda: os.startfile(self.run)),
        ):
            ttk.Button(controls, text=label, command=action).pack(side='left', padx=(0, 8), ipady=4)

        window.bind('<space>', lambda _e: self.key(CROWN_CLICK))
        window.bind('<KeyRelease-l>', lambda _e: self.key('gpio0 Pulse 1 false 1200'))
        window.bind('<KeyRelease-L>', lambda _e: self.key('gpio0 Pulse 1 false 1200'))
        window.bind('<Up>', lambda _e: self.key('i2c0.ots Rotate -400'))
        window.bind('<Down>', lambda _e: self.key('i2c0.ots Rotate 400'))
        window.bind('<KeyRelease-g>', lambda _e: self.toggle_green())
        window.bind('<KeyRelease-G>', lambda _e: self.toggle_green())
        self.screen.bind('<MouseWheel>', lambda e: self.key(f'i2c0.ots Rotate {400 if e.delta < 0 else -400}'))
        window.protocol('WM_DELETE_WINDOW', self.close)
        window.after(0, self.start)

    def toggle_green(self):
        self.green = not self.green
        self.last_sig = None

    def start(self):
        env = os.environ.copy()
        env['RENODE'] = str(LOCAL / 'tools/renode-1.17.1-windows/renode_1.17.1-portable/renode.exe')
        env['TEMP'] = env['TMP'] = str(LOCAL / 'tmp')
        py = LOCAL / 'companion-win/Scripts/python.exe'
        if not py.is_file():
            py = Path(sys.executable)
        cmd = [str(py), '-B', str(EMU / 'scripts/boot-ap.py'), str(self.firmware),
               '--output', str(self.machine), '--live']
        if self.resources:
            cmd.append('--resources')
        if self.fonts:
            cmd.extend(['--fonts', str(self.fonts)])
        try:
            with (self.run / 'launcher.log').open('wb') as log:
                self.process = subprocess.Popen(
                    cmd, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT,
                    env=env, creationflags=subprocess.CREATE_NO_WINDOW
                )
        except OSError as err:
            self.status.set(f'启动失败: {err}')
            return
        self.refresh()

    def refresh(self):
        if self.closing:
            return
        frame = self.machine / 'frame.pgm'
        try:
            st = frame.stat()
            sig = (st.st_mtime_ns, st.st_size, self.green)
            if sig != self.last_sig:
                raw = frame.read_bytes()
                data = pgm_to_green_ppm(raw) if self.green else raw
                img = tk.PhotoImage(data=data, format='PPM')
                self.image = img.subsample(self.scale) if self.scale > 1 else img
                self.screen.configure(image=self.image, text='')
                mode = '波导绿光' if self.green else '原始灰阶'
                self.status.set(f'实时运行中 · {self.firmware.name} · 双眼 {img.width()}×{img.height()} ({mode})')
                self.last_sig = sig
        except (OSError, tk.TclError):
            pass
        if self.process and self.process.poll() is None:
            self.window.after(30, self.refresh)
        else:
            rc = self.process.returncode if self.process else -1
            self.status.set(f'模拟器已退出 (code={rc})，点击「打开日志目录」查看 uart0.log / renode.log')

    def send(self, command: str):
        if not self.process or self.process.poll() is not None:
            return
        try:
            self.process.stdin.write((command + '\n').encode('ascii'))
            self.process.stdin.flush()
        except OSError:
            self.status.set('模拟器输入管道已关闭')

    def key(self, command: str):
        self.send(command)
        return 'break'

    def close(self):
        if self.closing:
            return
        self.closing = True
        self.send('quit')
        self.window.withdraw()
        deadline = time.monotonic() + 6

        def wait_exit():
            if not self.process or self.process.poll() is not None:
                self.window.destroy()
            elif time.monotonic() >= deadline:
                self.process.terminate()
                self.window.destroy()
            else:
                self.window.after(100, wait_exit)

        wait_exit()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('firmware', nargs='?', type=Path,
                        default=LOCAL / 'firmware/strix-1.0.4.12',
                        help='firmware folder containing OtaFileInfo.json')
    parser.add_argument('--no-resources', action='store_true',
                        help='do not mount stock LittleFS resources/fonts (use for standalone custom AP)')
    parser.add_argument('--gray', action='store_true', help='start in raw grayscale instead of waveguide green')
    args = parser.parse_args()
    fonts = None if args.no_resources else (LOCAL / 'fonts')
    window = tk.Tk()
    LiveViewer(window, args.firmware, not args.no_resources, fonts, not args.gray)
    window.mainloop()


if __name__ == '__main__':
    main()
