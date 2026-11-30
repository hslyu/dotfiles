"""Real tmux transport test; a fake client acknowledges Kitty but does not render pixels."""
import base64
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import signal
import shutil
import struct
import subprocess
import tempfile
import termios
import time
import unittest


@unittest.skipUnless(os.environ.get('CODEX_INLINE_TMUX_TESTS') == '1' and shutil.which('tmux')
                     and os.environ.get('CODEX_INLINE_RUST_PROBE'), 'Enable real tmux/probe tests')
class KittyTransportTests(unittest.TestCase):
    def test_upload_once_move_crop_and_return_without_image_retransmission(self):
        probe = os.environ['CODEX_INLINE_RUST_PROBE']
        key = os.environ.get('CODEX_INLINE_BENCH_KEY', '45637de577bd8aa6')
        with tempfile.TemporaryDirectory(prefix='inline-kitty-wire-') as temporary:
            root = Path(temporary)
            socket = str(root/'socket')
            env = {**os.environ, 'TERM': 'wezterm', 'CODEX_INLINE_MEDIA': '1',
                   'CODEX_INLINE_RENDERER': '/not-needed-for-rust-painter', 'CODEX_INLINE_PROBE_TEXT': '1',
                   'CODEX_INLINE_PROBE_ALT': '1'}
            env.pop('TMUX', None)
            env.pop('TMUX_PANE', None)
            env.pop('CODEX_INLINE_PROTOCOL', None)

            def tmux(*args):
                return subprocess.check_output(['tmux', '-S', socket, *args], env=env,
                                               text=True, timeout=5).strip()

            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 42, 190, 3800, 1848))
            client = None
            pending = bytearray()
            terminal_wire = bytearray()

            def model_check(expected, source_top=0, label='frame'):
                model = os.environ.get('CODEX_INLINE_WEZTERM_MODEL')
                if not model:
                    return
                dump = root/(label+'.wire')
                dump.write_bytes(terminal_wire)
                data = json.loads(subprocess.check_output([model, str(dump)], timeout=10))
                artifacts = os.environ.get('CODEX_INLINE_WIRE_ARTIFACTS')
                if artifacts:
                    destination = Path(artifacts)
                    destination.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(dump, destination/dump.name)
                    (destination/(label+'.json')).write_text(json.dumps(data))
                cells = data['cells']
                actual = {(c[0], c[1]) for c in cells}
                self.assertEqual(actual, expected, f'{label}: orphaned/missing image cells')
                self.assertEqual(len(cells), len(expected), f'{label}: stacked image fragments')
                if expected:
                    x0 = min(x for x, _ in expected)
                    y0 = min(y for _, y in expected)
                    cache_home = Path(env.get('XDG_CACHE_HOME', str(Path.home()/'.cache')))
                    meta = json.loads((cache_home/'codex-inline/render'/key/'media.json').read_text())
                    for x, y, image_id, placement_id, u, v, _, _ in cells:
                        self.assertIsNotNone(image_id, f'{label}: stale native SIXEL')
                        self.assertEqual(placement_id, 1)
                        self.assertAlmostEqual(u, (x-x0)/meta['cols'], places=5)
                        self.assertAlmostEqual(v, (source_top+y-y0)/meta['rows'], places=5)

            def read(seconds=.4):
                output = bytearray()
                deadline = time.monotonic()+seconds
                while time.monotonic() < deadline:
                    if not select.select([master], [], [], max(0, deadline-time.monotonic()))[0]:
                        break
                    chunk = os.read(master, 1_000_000)
                    output.extend(chunk)
                    terminal_wire.extend(chunk)
                    pending.extend(chunk)
                    if b'\x1b[c' in chunk:
                        os.write(master, b'\x1b[?62;4c')
                    if b'\x1b[6n' in chunk:
                        os.write(master, b'\x1b[1;1R')
                    # Query bytes have passed through an actual tmux server.
                    while (match := re.search(rb'\x1b_Ga=q,[^\x1b]*i=(\d+);AAAA\x1b\\', pending)):
                        os.write(master, b'\x1b_Gi='+match[1]+b';OK\x1b\\')
                        del pending[:match.end()]
                return bytes(output)

            try:
                tmux('-f', '/dev/null', 'new-session', '-d', '-s', 'wire', '-x', '190', '-y', '42', 'sleep 300')
                tmux('set-option', '-g', 'allow-passthrough', 'on')
                tmux('set-window-option', '-g', 'remain-on-exit', 'on')
                tmux('set-option', '-g', 'focus-events', 'on')
                tmux('set-option', '-g', 'status-left', '#{?client_prefix,PREFIX,root}')
                tmux('set-option', '-g', 'status-position', 'top')
                tmux('set-option', '-g', 'pane-border-status', 'top')
                # A right-hand pane validates both offsets without reducing the
                # 90-column figure. The top status and border consume two rows.
                pane = tmux('split-window', '-h', '-l', '100', '-P', '-F', '#{pane_id}', 'sleep 300')
                client = subprocess.Popen(['tmux', '-S', socket, '-T', 'sixel', 'attach-session', '-t', 'wire'],
                                          stdin=slave, stdout=slave, stderr=slave, env=env, start_new_session=True)
                read(.5)
                os.write(master, b'\x1b[I')
                read(.1)
                # Fresh detached windows can retain default 16x32 native
                # pixels until a character-size change. Match both transports
                # to the same real 20x44 client before comparing wire volume.
                for columns in [191, 190]:
                    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 42, columns, columns*20, 1848))
                    os.kill(client.pid, signal.SIGWINCH)
                    read(.2)
                self.assertEqual(tmux('display-message', '-p', '-t', pane,
                                      '#{window_cell_width}|#{window_cell_height}'), '20|44')
                # The real Rust geometry query must not share/modify the
                # startup probe's file description. tmux clears O_NONBLOCK
                # on inherited stdin; that caused the second-Enter stall.
                input_master, input_slave = pty.openpty()
                try:
                    flags = fcntl.fcntl(input_slave, fcntl.F_GETFL)
                    fcntl.fcntl(input_slave, fcntl.F_SETFL, flags | os.O_NONBLOCK)
                    subprocess.run([probe, 'paint', key, '0', '1', '90', str(root/'input-check.bin')],
                                   stdin=input_slave, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                   env={**env, 'TMUX': socket+',1,0', 'TMUX_PANE': pane},
                                   check=True, timeout=5)
                    self.assertTrue(fcntl.fcntl(input_slave, fcntl.F_GETFL) & os.O_NONBLOCK,
                                    'tmux query changed its parent startup reader to blocking')
                finally:
                    os.close(input_master)
                    os.close(input_slave)
                native_packet = root/'native-packet.bin'
                tmux('respawn-pane', '-k', '-t', pane, probe, 'paint', key, '0', '18', '90', str(native_packet), 'hold')
                native_initial = read(.6)
                self.assertIn(b'\x1bP', native_initial)
                tmux('send-keys', '-l', '-t', pane, 'crop 1 17 1')
                tmux('send-keys', '-t', pane, 'Enter')
                native_scroll = read(.6)
                self.assertEqual(len(re.findall(rb'\x1bP[^q]*q', native_scroll)), 1)
                measurements = {'native_scroll_app_bytes': native_packet.stat().st_size,
                                'native_scroll_wire_bytes': len(native_scroll)}
                packet = root/'packet.bin'
                tmux('respawn-pane', '-k', '-t', pane, probe, 'kitty', key, '0', '18', '90', str(packet), 'hold')
                initial = read(2)
                self.assertTrue(packet.exists(), tmux('capture-pane', '-p', '-t', pane))
                first = packet.read_bytes()
                self.assertEqual(tmux('show-options', '-p', '-t', pane, '-v', 'allow-passthrough'), 'all')
                self.assertGreaterEqual(int(tmux('show-options', '-s', '-v', 'input-buffer-size')), 32*1024*1024)
                self.assertIn(b'a=t,', initial)
                self.assertIn(b'a=p,', initial)
                self.assertNotIn(b'tmux;', initial, 'the physical client must receive unwrapped commands')
                chunks = re.findall(rb'\x1b_G([^;\x1b]+);([A-Za-z0-9+/=]*)\x1b\\', initial)
                payload = bytearray()
                uploading = False
                for header, data in chunks:
                    if b'a=t,' in header:
                        self.assertFalse(uploading)
                        uploading = True
                    if uploading:
                        self.assertLessEqual(len(data), 4096)
                        payload.extend(base64.b64decode(data, validate=True))
                        if b'm=0' in header:
                            uploading = False
                self.assertFalse(uploading)
                cache_home = Path(env.get('XDG_CACHE_HOME', str(Path.home()/'.cache')))
                self.assertEqual(payload, (cache_home/'codex-inline/render'/key/'image.png').read_bytes())
                left = int(tmux('display-message', '-p', '-t', pane, '#{pane_left}'))
                top = int(tmux('display-message', '-p', '-t', pane, '#{pane_top}'))
                self.assertIn(f'\x1b[{top+1+2+1};{left+3+1}H\x1b_Ga=p,'.encode(), initial)
                rectangle = lambda y, rows: {(x, row) for x in range(left+3, left+93)
                                             for row in range(top+1+y, top+1+y+rows)}
                model_check(rectangle(2, 18), label='initial')
                measurements.update(initial_app_bytes=len(first), initial_wire_bytes=len(initial))
                for frame_number, command in enumerate(['crop 1 17 1', 'crop 4 3 0', 'crop 0 18 2'], 2):
                    tmux('send-keys', '-l', '-t', pane, command)
                    tmux('send-keys', '-t', pane, 'Enter')
                    wire = read(.6)
                    self.assertIn(b'a=p,', wire, wire[-2000:])
                    self.assertNotIn(b'a=t,', wire)
                    self.assertNotIn(b'm=1;', wire)
                    label = f'FRAME-TEXT-{frame_number}'.encode()
                    self.assertIn(label, wire)
                    # Retire old placements before text can move their cells;
                    # flush tmux's queued text before placing replacements.
                    self.assertLess(wire.index(b'a=d,d=i,'), wire.index(label))
                    self.assertLess(wire.index(label), wire.index(b'a=p,'))
                    begin = wire.rfind(b'\x1b[?2026h', 0, wire.index(b'a=d,d=i,'))
                    self.assertGreaterEqual(begin, 0)
                    self.assertGreater(wire.index(b'\x1b[?2026l', begin), wire.index(b'a=p,'))
                    self.assertLess(len(wire), 768)
                    self.assertLess(packet.stat().st_size, 256)
                    measurements[command] = {'app_bytes': packet.stat().st_size, 'wire_bytes': len(wire)}
                    _, source_top, visible_rows, screen_y = command.split()
                    model_check(rectangle(int(screen_y), int(visible_rows)), int(source_top), f'page-{frame_number}')
                left_pane = tmux('display-message', '-p', '-t', 'wire:0.0', '#{pane_id}')
                tmux('select-pane', '-t', left_pane)
                read(.7)
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                hidden = read(.5)
                self.assertNotIn(b'a=p,', hidden)
                self.assertIn(b'a=d,d=i,', hidden)
                model_check(set(), label='other-pane')
                tmux('select-pane', '-t', pane)
                read(.7)
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                restored = read(.5)
                self.assertIn(b'a=p,', restored)
                self.assertNotIn(b'a=t,', restored)
                model_check(rectangle(2, 18), label='returned-pane')
                os.write(master, b'\x1b[O')
                read(.7)
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                unfocused = read(.5)
                self.assertNotIn(b'a=p,', unfocused)
                model_check(set(), label='unfocused')
                os.write(master, b'\x1b[I')
                read(.7)
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                refocused = read(.5)
                self.assertIn(b'a=p,', refocused)
                self.assertNotIn(b'a=t,', refocused)
                model_check(rectangle(2, 18), label='refocused')
                # Two fullscreen applications share the physical alternate
                # screen. Unlike switching to a shell, this doesn't reset it.
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                read(.6)
                tmux('new-window', '-P', '-F', '#{window_id}',
                     "printf '\\033[?1049h'; sleep 300")
                read(.7)
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                hidden_window = read(.5)
                self.assertIn(b'a=d,d=i,', hidden_window,
                              'tmux must forward deletion from an invisible window')
                self.assertNotIn(b'a=p,', hidden_window)
                model_check(set(), label='other-fullscreen-window')
                tmux('select-window', '-t', 'wire:0')
                read(.7)
                tmux('send-keys', '-l', '-t', pane, 'repaint')
                tmux('send-keys', '-t', pane, 'Enter')
                returned_window = read(.5)
                self.assertIn(b'a=p,', returned_window)
                self.assertNotIn(b'a=t,', returned_window)
                model_check(rectangle(2, 18), label='returned-fullscreen-window')
                # This probe consumes actual terminal focus events and draws
                # from the normal wake callback, with no scripted repaint.
                delayed_bin = root/'bin'
                delayed_bin.mkdir()
                delayed_tmux = delayed_bin/'tmux'
                # Hold the observer query long enough to expose an empty
                # FocusGained frame without delaying keyboard processing.
                delayed_tmux.write_text('#!/bin/sh\nif [ "$1" = display-message ]; then sleep .04; fi\n'
                                        'exec '+shlex.quote(shutil.which('tmux'))+' "$@"\n')
                delayed_tmux.chmod(0o755)
                tmux('respawn-pane', '-k', '-t', pane, 'env', '-u', 'CODEX_INLINE_PROBE_TEXT',
                     'PATH='+str(delayed_bin)+os.pathsep+env.get('PATH',''),
                     probe, 'kitty-focus', key, '0', '18', '90', str(packet), 'hold')
                self.assertIn(b'a=p,', read(2))
                latencies = []
                for cycle in range(3):
                    tmux('select-pane', '-t', left_pane)
                    self.assertIn(b'a=d,d=i,', read(.7))
                    # Switch just after a hidden heartbeat. A polling-only
                    # implementation then waits almost the entire 500 ms.
                    stamp = packet.stat().st_mtime_ns
                    deadline = time.monotonic()+.7
                    while packet.stat().st_mtime_ns == stamp and time.monotonic() < deadline:
                        read(.005)
                    self.assertNotEqual(packet.stat().st_mtime_ns, stamp)
                    read(.01)
                    frames = Path(str(packet)+'.frames')
                    frame_start = frames.stat().st_size
                    start = time.monotonic()
                    tmux('select-pane', '-t', pane)
                    returned = bytearray()
                    while b'a=p,' not in returned and time.monotonic()-start < .25:
                        returned.extend(read(.005))
                    elapsed = time.monotonic()-start
                    self.assertIn(b'a=p,', returned, 'focus return waited for the periodic observer')
                    self.assertNotIn(b'a=t,', returned)
                    latencies.append(round(elapsed*1000, 3))
                    read(.06)
                    committed = frames.read_bytes()[frame_start:]
                    sync_end = b'\x1bPtmux;\x1b\x1b[?2026l\x1b\\'
                    self.assertIn(sync_end, committed)
                    self.assertIn(b'a=p,', committed[:committed.index(sync_end)],
                                  'a blank image frame flashed before restoration')
                    model_check(rectangle(2, 18), label=f'immediate-focus-{cycle}')
                measurements['focus_return_ms'] = latencies
                # The window-name plugin sets tmux options after keyboard
                # switches, repeatedly erasing client-owned images. Exercise
                # the actual dotfiles hook with a tiny renamer fixture.
                marker = root/'renames'
                renamer = root/'rename.sh'
                renamer.write_text('#!/bin/sh\nprintf "called\\n" >> '+shlex.quote(str(marker))+'\n'
                                   'exec tmux -S '+shlex.quote(socket)+' set-option -g @rename-test 1\n')
                renamer.chmod(0o755)
                configuration = Path(__file__).resolve().parents[2]/'tmux/.tmux.conf'
                hook = configuration.read_text().split("set-hook -g 'after-select-window[8921]'", 1)[1]
                hook = "set-hook -g 'after-select-window[8921]'"+hook
                hook = hook.replace('~/.tmux/plugins/tmux-window-name/scripts/rename_session_windows.py', str(renamer))
                guarded = root/'guard.conf'
                guarded.write_text(hook)
                tmux('source-file', str(guarded))
                read(.6)
                # A prefix changes the status line before next-window runs.
                # Exercise real client input, not only select-window over IPC.
                for cycle in range(2):
                    os.write(master, b'\x02')
                    read(.08)
                    model_check(rectangle(2, 18), label=f'prefix-held-{cycle}')
                    os.write(master, b'n')
                    self.assertIn(b'a=d,d=i,', read(.3))
                    renames = marker.read_text().count('called')
                    self.assertEqual(renames, cycle+1, 'normal windows must still update their names')
                    model_check(set(), label=f'prefix-away-{cycle}')
                    os.write(master, b'\x02')
                    read(.08)
                    os.write(master, b'n')
                    restored = read(.3)
                    self.assertIn(b'a=p,', restored)
                    self.assertNotIn(b'a=t,', restored)
                    self.assertEqual(marker.read_text().count('called'), renames,
                                     'entering an image pane ran the full-screen repaint loop')
                    model_check(rectangle(2, 18), label=f'prefix-return-{cycle}')
                destination = os.environ.get('CODEX_INLINE_WIRE_REPORT')
                if destination:
                    Path(destination).write_text(json.dumps(measurements, indent=2))
            finally:
                try:
                    tmux('kill-server')
                except subprocess.CalledProcessError:
                    pass
                if client is not None:
                    client.wait(timeout=3)
                os.close(master)
                os.close(slave)
