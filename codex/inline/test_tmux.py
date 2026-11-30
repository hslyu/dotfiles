"""Opt-in real PTY/tmux regression: CODEX_INLINE_TMUX_TESTS=1 python3 -m unittest discover."""
import fcntl
import importlib.util
import os
from pathlib import Path
import pty
import re
import select
import shutil
import struct
import subprocess
import tempfile
import termios
import time
import unittest
from unittest.mock import patch
from PIL import Image

spec = importlib.util.spec_from_file_location('tmux_render', Path(__file__).with_name('render.py'))
render = importlib.util.module_from_spec(spec)
spec.loader.exec_module(render)


@unittest.skipUnless(os.environ.get('CODEX_INLINE_TMUX_TESTS') == '1' and shutil.which('tmux'),
                     'Enable CODEX_INLINE_TMUX_TESTS=1 for the isolated real tmux/PTY test')
class TmuxTests(unittest.TestCase):
    def test_split_pane_position_adjacent_text_redraw_and_reattach(self):
        with tempfile.TemporaryDirectory(prefix='codex-inline-tmux-') as temporary:
            root = Path(temporary)
            socket = str(root/'socket')
            env = {**os.environ, 'TERM': 'wezterm',
                   'XDG_CACHE_HOME': str(root/'cache-home'),
                   'CODEX_INLINE_MEDIA': '1', 'CODEX_INLINE_RENDERER': str(root/'no-python-helper')}
            rust_probe = os.environ.get('CODEX_INLINE_RUST_PROBE')
            env.pop('TMUX', None)
            env.pop('TMUX_PANE', None)

            def tmux(*args):
                return subprocess.check_output(['tmux', '-S', socket, *args], env=env,
                                               text=True, timeout=3).strip()

            master, slave = pty.openpty()
            client = None

            def attach(width, height):
                nonlocal client
                fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, 80, 80*width, 30*height))
                client = subprocess.Popen(['tmux', '-S', socket, '-T', 'sixel', 'attach-session', '-t', 'probe'],
                                          stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)

            def read(seconds=.2):
                output = b''
                deadline = time.monotonic()+seconds
                while time.monotonic() < deadline:
                    if select.select([master], [], [], max(0, deadline-time.monotonic()))[0]:
                        chunk = os.read(master, 1_000_000)
                        output += chunk
                        if b'\x1b[c' in chunk:
                            os.write(master, b'\x1b[?62;4c')
                        if b'\x1b[6n' in chunk:
                            os.write(master, b'\x1b[1;1R')
                return output

            try:
                tmux('-f', '/dev/null', 'new-session', '-d', '-s', 'probe', '-x', '80', '-y', '30', 'sleep 300')
                if tmux('display-message', '-p', '#{sixel_support}') != '1':
                    self.skipTest('tmux was built without native Sixel support')
                tmux('set-option', '-g', 'status-position', 'top')
                tmux('set-option', '-g', 'pane-border-status', 'top')
                tmux('set-option', '-as', 'terminal-features', ',wezterm:sync')
                pane = tmux('split-window', '-h', '-P', '-F', '#{pane_id}', '-t', 'probe:0', 'sleep 300')
                tty = tmux('display-message', '-p', '-t', pane, '#{pane_tty}')
                attach(20, 44)
                read(.5)
                self.assertIn('sync', tmux('display-message', '-p', '-t', pane, '#{client_termfeatures}').split(','))
                image = root/'image.png'
                Image.new('RGB', (900, 500), 'red').save(image)
                with patch.dict(os.environ, {**env, 'TMUX': socket+',1,0', 'TMUX_PANE': pane}), \
                        patch.object(render, 'CACHE', root/'cache-home/codex-inline/render'):
                    self.assertEqual(render.tmux_geometry(), (20, 44))
                    media = render.prepare('image', str(image), 32, str(root))
                    for cell in [(20, 44), (10, 22)]:
                        if cell == (10, 22):
                            tmux('detach-client')
                            client.wait(timeout=3)
                            read()
                            attach(*cell)
                            read(.5)
                        self.assertEqual(render.tmux_geometry(), cell)
                        if rust_probe:
                            packet_file = root/'rust-packet.bin'
                            if cell == (20, 44):
                                tmux('respawn-pane', '-k', '-t', pane, rust_probe, 'paint', media['key'],
                                     '1', '1', '12', str(packet_file), 'hold')
                            else:
                                read(.7)
                                tmux('send-keys', '-t', pane, 'repaint', 'Enter')
                            painted = read(.5)
                            tty = tmux('display-message', '-p', '-t', pane, '#{pane_tty}')
                            packet = packet_file.read_bytes()
                            # This process runs in the pane and must discover cell
                            # size without env overrides or a Python helper.
                            geometry = Path(str(packet_file)+'.geometry').read_text()
                            self.assertIn(f'cell: Some([{cell[0]}, {cell[1]}])', geometry)
                        else:
                            packet = render.paint(media['key'], 1, 1, True, cols=12)
                            with open(tty, 'wb', buffering=0) as output:
                                output.write(b'\x1b7\x1b[3;4H'+packet+b'\x1b8')
                            painted = read()
                        size = re.search(rb'"1;1;(\d+);(\d+)', packet)
                        self.assertEqual((int(size[1]), int(size[2])), (12*cell[0], cell[1]//6*6))
                        # One top status row + pane border row + local (x=3,y=2).
                        self.assertRegex(painted, rb'\x1b\[5;45H\x1bP[^q]*q')
                        # A partial SIXEL band must not reserve an extra row:
                        # writing the next paragraph must leave the image intact.
                        with open(tty, 'wb', buffering=0) as output:
                            output.write(b'\x1b[4;1HAFTER IMAGE')
                        read()
                        self.assertIn('AFTER IMAGE', tmux('capture-pane', '-p', '-t', pane))
                        tmux('refresh-client')
                        redraw = read()
                        self.assertRegex(redraw, rb'\x1bP[^q]*q')
                        self.assertIn(b'\x1b[?2026h', redraw)
                        self.assertIn(b'\x1b[?2026l', redraw)
                        raster_start = redraw.index(b'\x1bP')
                        raster_end = redraw.index(b'\x1b\\', raster_start)+2
                        self.assertLess(redraw.index(b'\x1b[?2026h'), raster_start)
                        self.assertGreater(redraw.rfind(b'\x1b[?2026l'), raster_end)
                        # Ordinary cells right of an image retain it; native tmux
                        # EL on that same row deletes it regardless of EL's x.
                        with open(tty, 'wb', buffering=0) as output:
                            output.write(b'\x1b[3;31H\x1b[44m'+b' '*9+b'\x1b[0m')
                        read()
                        tmux('refresh-client')
                        self.assertRegex(read(), rb'\x1bP[^q]*q')
                        with open(tty, 'wb', buffering=0) as output:
                            output.write(b'\x1b[3;31H\x1b[44m\x1b[K\x1b[0m')
                        read()
                        tmux('refresh-client')
                        self.assertNotRegex(read(), rb'\x1bP[^q]*q')
                        with open(tty, 'wb', buffering=0) as output:
                            output.write(b'\x1b7\x1b[3;4H'+packet+b'\x1b8')
                        read()
                        tmux('refresh-client')
                        self.assertRegex(read(), rb'\x1bP[^q]*q')
                        if rust_probe:
                            scroll_file = root/f'scroll-{cell[0]}.bin'
                            subprocess.run([rust_probe, 'paint', media['key'], '1', '3', '12', str(scroll_file)],
                                           env=dict(os.environ), check=True, capture_output=True, timeout=5)
                            scroll = scroll_file.read_bytes()
                        else:
                            scroll = render.paint(media['key'], 1, 3, True, cols=12)
                        begin = scroll.index(b'\x1bP0')
                        end = scroll.index(b'\x1b\\', begin)+2
                        sixel = scroll[begin:end]
                        previous_rows = set()
                        # Scroll up to the pane's first row and back down,
                        # repainting text beside every three-row image slice.
                        for row in [6, 5, 4, 3, 2, 1, 2, 3, 4, 5, 6]:
                            current_rows = set(range(row, row+3))
                            update = b'\x1b7'+f'\x1b[{row};4H'.encode()+sixel+b'\x1b8'
                            for old in sorted(previous_rows-current_rows):
                                update += f'\x1b[{old};1H\x1b[K'.encode()
                            for image_row in current_rows:
                                update += f'\x1b[{image_row};31H\x1b[44m'.encode()+b' '*9+b'\x1b[0m'
                            with open(tty, 'wb', buffering=0) as output:
                                output.write(update)
                            read(.03)
                            tmux('refresh-client')
                            refreshed = read(.03)
                            self.assertRegex(refreshed, rb'\x1b\['+str(row+2).encode()+rb';45H\x1bP[^q]*q')
                            previous_rows = current_rows

            finally:
                try:
                    tmux('kill-server')
                except subprocess.CalledProcessError:
                    pass
                if client is not None:
                    client.wait(timeout=3)
                os.close(master)
                os.close(slave)

@unittest.skipUnless(os.environ.get('CODEX_INLINE_RUST_PROBE'), 'Build and set CODEX_INLINE_RUST_PROBE')
class RustProbeTests(unittest.TestCase):
    def test_image_preparation_runs_without_python_or_other_executables(self):
        with tempfile.TemporaryDirectory(prefix='inline-rust-image-') as temporary:
            root = Path(temporary)
            source = root/'그림 image.png'
            Image.new('RGBA', (900, 500), (20, 100, 200, 180)).save(source)
            env = {**os.environ, 'PATH': str(root/'empty-path'),
                   'TMUX': '', 'TMUX_PANE': '', 'XDG_CACHE_HOME': str(root/'cache'),
                   'CODEX_INLINE_MEDIA': '1', 'CODEX_INLINE_RENDERER': str(root/'missing.py'),
                   'CODEX_INLINE_CELL_WIDTH': '20', 'CODEX_INLINE_CELL_HEIGHT': '44'}
            result = subprocess.run([os.environ['CODEX_INLINE_RUST_PROBE'], 'image', str(source)],
                                    capture_output=True, text=True, env=env, check=True, timeout=5)
            match = re.search('\ue000([0-9a-f]{16}):00:(\\d+)\ue001', result.stdout)
            self.assertIsNotNone(match, result.stdout)
            metadata = root/'cache/codex-inline/render'/match[1]/'media.json'
            self.assertTrue(metadata.exists())
            self.assertLessEqual(int(match[2]), 96)
