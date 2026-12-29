"""Safety and lifecycle checks. Run: python3 -m unittest discover -s bin/tests."""
import contextlib
import importlib.util
import importlib.machinery
import io
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import types
import unittest
from unittest.mock import patch

source = Path(__file__).resolve().parents[1] / 'ropen'
if not source.exists():
    source = Path(__file__).with_name('ropen')
loader = importlib.machinery.SourceFileLoader('ropen', str(source))
spec = importlib.util.spec_from_loader(loader.name, loader)
m = importlib.util.module_from_spec(spec)
loader.exec_module(m)


class RopenTests(unittest.TestCase):
    def test_transfers_only_probe_control_socket_owners(self):
        sock = '/tmp/ropen-control-user-' + 'a' * 40 + '.sock'
        rows = f'tcp pid=11\nunix {sock} pid=12\nunix {sock} pid=13\n'
        def owner(pid):
            return dict(pid=pid, uid=os.getuid() + (pid == 13), name='sshd')
        with patch.object(m.subprocess, 'run', return_value=types.SimpleNamespace(
                returncode=0, stdout=rows)), patch.object(m, 'process', side_effect=owner) as probe:
            self.assertEqual([p['pid'] for p, _ in m.listeners(control_only=True)], [12])
            self.assertEqual([call.args[0] for call in probe.call_args_list], [12, 13])
            self.assertEqual([p['pid'] for p, _ in m.listeners()], [11, 12])

    def test_reset_only_selects_owned_ssh_listeners(self):
        uid = os.getuid()
        rows = [({'pid': 11, 'uid': uid, 'name': 'sshd'}, 'tcp'),
                ({'pid': 11, 'uid': uid, 'name': 'sshd'}, 'unix'),
                ({'pid': 12, 'uid': uid, 'name': 'python3'}, 'tcp'),
                ({'pid': 13, 'uid': uid + 1, 'name': 'sshd'}, 'tcp')]
        with patch.object(m.Path, 'glob', return_value=[]):
            self.assertEqual([p['pid'] for p in m.reset_targets(rows)], [11])

    def test_recycled_pid_is_never_signalled(self):
        original = {'pid': 11, 'start': '123', 'uid': os.getuid(), 'name': 'sshd'}
        with patch.object(m, 'process', return_value={**original, 'start': '456'}), \
                patch.object(m.os, 'kill') as kill:
            m.stop_targets([original])
            kill.assert_not_called()

    def test_stop_signals_verified_transport(self):
        original = {'pid': 11, 'start': '123', 'uid': os.getuid(), 'name': 'sshd'}
        with patch.object(m, 'process', return_value=original), patch.object(m.os, 'kill') as kill:
            m.stop_targets([original])
            kill.assert_called_once_with(11, signal.SIGTERM)

    def test_dry_run_does_not_spawn_cleanup(self):
        with patch.object(m, 'listeners', return_value=[]), \
                patch.object(m, 'reset_targets', return_value=[{'pid': 11, 'name': 'sshd'}]), \
                patch.object(m.subprocess, 'Popen') as popen, contextlib.redirect_stdout(io.StringIO()):
            m.reset(True)
            popen.assert_not_called()

    def test_tunnel_failure_still_cancels(self):
        result = types.SimpleNamespace(returncode=0, stdout='34567\n', stderr='')
        with tempfile.TemporaryDirectory() as home, \
                patch.dict(os.environ, {}, clear=True), patch.object(m.Path, 'home', return_value=Path(home)), \
                patch.object(m, 'control_socket', return_value='/tmp/test.sock'), \
                patch.object(m, 'mux', return_value=result) as mux:
            with self.assertRaisesRegex(RuntimeError, 'transfer failed'):
                with m.tunnel() as (port, identity):
                    self.assertEqual(port, 34567)
                    raise RuntimeError('transfer failed')
            self.assertEqual([c.args[1] for c in mux.call_args_list], ['forward', 'cancel'])


class LocalOpenTests(unittest.TestCase):
    """Exercise the receiving shell and launcher without SSH or a desktop app."""

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix='ropen test ')
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.home = self.root / 'local home'
        self.home.mkdir()
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        for name, body in [('uname', 'echo Darwin'),
                           ('open', 'printf "%s\\n" "$1" > "$HOME/opened"')]:
            script = self.bin / name
            script.write_text('#!/bin/sh\n' + body + '\n')
            script.chmod(0o700)
        self.env = {**os.environ, 'HOME': str(self.home),
                    'PATH': str(self.bin) + ':' + os.environ['PATH']}
        self.cache = self.home / 'Library/Caches/ropen'

    def transfer(self, source, host='server-a', no_open=False, no_mkdir=False):
        results = []
        real_run = subprocess.run

        def receive(command, **kwargs):
            result = real_run(command, capture_output=True, env=self.env,
                              cwd=self.root, **kwargs)
            results.append(result)
            return result

        with patch.object(m, 'tunnel', return_value=contextlib.nullcontext((123, 'test'))), \
                patch.object(m, 'transfer_command', return_value=['/bin/sh', '-c']), \
                patch.object(m.socket, 'gethostname', return_value=host), \
                patch.object(m.subprocess, 'run', side_effect=receive):
            m.open_file(types.SimpleNamespace(file=str(source), no_open=no_open,
                                              no_mkdir=no_mkdir))
        self.assertEqual(results[0].returncode, 0, results[0].stderr)
        return Path((self.home / 'opened').read_text().rstrip('\n')) if not no_open else None

    def source(self, folder='project', name='main.pdf', data=b'first version'):
        path = self.root / folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def test_open_reuses_cache_and_leaves_downloads_untouched(self):
        downloads = self.home / 'Downloads'
        downloads.mkdir()
        original = downloads / 'main.pdf'
        original.write_bytes(b'keep this download')
        source = self.source()
        opened = self.transfer(source)
        self.assertTrue(opened.is_relative_to(self.cache))
        self.assertEqual(opened.read_bytes(), b'first version')
        source.write_bytes(b'updated version')
        self.assertEqual(self.transfer(source), opened)
        self.assertEqual(opened.read_bytes(), b'updated version')
        self.assertEqual(original.read_bytes(), b'keep this download')
        self.assertEqual(len(list(self.cache.glob('*/main.pdf'))), 1)
        self.assertEqual(list(self.cache.glob('*/.ropen-transfer.*')), [])

    def test_projects_and_servers_do_not_collide(self):
        first = self.source('project one')
        second = self.source('project two', data=b'another project')
        paths = [self.transfer(first), self.transfer(second),
                 self.transfer(first, host='server-b')]
        self.assertEqual(len(set(paths)), 3)
        self.assertEqual([p.read_bytes() for p in paths],
                         [b'first version', b'another project', b'first version'])

    def test_no_open_still_saves_download_without_cache(self):
        self.transfer(self.source(), no_open=True)
        self.assertEqual((self.home / 'Downloads/main.pdf').read_bytes(), b'first version')
        self.assertFalse(self.cache.exists())
        self.assertFalse((self.home / 'opened').exists())

    def test_expiry_only_removes_old_marked_cache_entries(self):
        expired = self.transfer(self.source('expired'))
        recent = self.transfer(self.source('recent'))
        unrelated = self.cache / 'unrelated'
        unrelated.mkdir()
        (unrelated / 'keep').write_text('keep')
        cutoff = time.time() - 24 * 60 * 60
        old = cutoff - 60
        fresh = cutoff + 60
        os.utime(recent.parent, (fresh, fresh))
        for path in (expired.parent, unrelated):
            os.utime(path, (old, old))
        self.transfer(self.source('new'))
        self.assertFalse(expired.parent.exists())
        self.assertTrue(recent.exists())
        self.assertTrue((unrelated / 'keep').exists())

    def test_failed_transfer_preserves_previous_copy(self):
        source = self.source()
        opened = self.transfer(source)
        cat = self.bin / 'cat'
        cat.write_text('#!/bin/sh\nprintf partial\nexit 1\n')
        cat.chmod(0o700)
        with self.assertRaisesRegex(RuntimeError, 'could not save/open'):
            self.transfer(source)
        self.assertEqual(opened.read_bytes(), b'first version')
        self.assertEqual(list(self.cache.glob('*/.ropen-transfer.*')), [])

    def test_linux_uses_xdg_cache(self):
        (self.bin / 'uname').write_text('#!/bin/sh\necho Linux\n')
        opener = self.bin / 'xdg-open'
        opener.write_text('#!/bin/sh\nprintf "%s\\n" "$1" > "$HOME/opened"\n')
        opener.chmod(0o700)
        self.env.update(XDG_CACHE_HOME=str(self.home / 'custom cache'), DISPLAY=':test')
        opened = self.transfer(self.source())
        self.assertTrue(opened.is_relative_to(self.home / 'custom cache/ropen'))
        self.assertEqual(opened.read_bytes(), b'first version')
        self.assertFalse((self.home / 'Downloads').exists())

    def test_special_filename_is_literal(self):
        name = "한글 'quoted' $(touch INJECTED);.txt"
        opened = self.transfer(self.source(name=name))
        self.assertEqual(opened.name, name)
        self.assertEqual(opened.read_bytes(), b'first version')
        self.assertFalse((self.root / 'INJECTED').exists())


if __name__ == '__main__':
    unittest.main()
