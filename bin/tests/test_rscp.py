"""Regression checks for rscp's shared tunnel and scp invocation."""
import importlib.machinery
import importlib.util
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import types
import unittest
from unittest.mock import patch

from test_ropen import m as ropen

loader = importlib.machinery.SourceFileLoader(
    'rscp', str(Path(__file__).resolve().parents[1] / 'rscp'))
spec = importlib.util.spec_from_loader(loader.name, loader)
rscp = importlib.util.module_from_spec(spec)
loader.exec_module(rscp)


class RscpTests(unittest.TestCase):
    def transfer(self, arguments, environment=None, status=0, error=None):
        allocated = types.SimpleNamespace(returncode=0, stdout='34567\n', stderr='')
        with tempfile.TemporaryDirectory() as home, \
                patch.dict(os.environ, environment or {}, clear=True), \
                patch.object(ropen.Path, 'home', return_value=Path(home)), \
                patch.object(ropen, 'control_socket', return_value='/tmp/test.sock'), \
                patch.object(ropen, 'mux', return_value=allocated) as mux, \
                patch.object(rscp.runpy, 'run_path', return_value=vars(ropen)), \
                patch.object(rscp.sys, 'argv', ['rscp'] + arguments), \
                patch.object(rscp.subprocess, 'run', return_value=types.SimpleNamespace(returncode=status),
                             side_effect=error) as run:
            if error:
                with self.assertRaises(type(error)):
                    rscp.main()
            else:
                self.assertEqual(rscp.main(), status)
            return run.call_args.args[0], [call.args[1] for call in mux.call_args_list]

    def test_clipboard_uses_one_noninteractive_tunnel(self):
        command, actions = self.transfer(['--clipboard'])
        self.assertEqual(actions, ['forward', 'cancel'])
        self.assertEqual(command[-4:], ['-oBatchMode=yes', '-T', 'localhost', 'sh -s'])
        self.assertNotIn('-X', command)
        _, actions = self.transfer(['--clipboard'], error=subprocess.TimeoutExpired('ssh', 15))
        self.assertEqual(actions, ['forward', 'cancel'])

    def test_wayland_clipboard_uses_raw_png_and_no_display(self):
        with tempfile.TemporaryDirectory() as directory:
            uname = Path(directory) / 'uname'
            uname.write_text('#!/bin/sh\necho Linux\n')
            uname.chmod(0o700)
            helper = Path(directory) / 'wl-paste'
            helper.write_text("""#!/bin/sh
test -z "$DISPLAY" || exit 1
case "$*" in
  --list-types) echo "${OFFER:-image/png}"; exit ;;
  "--no-newline --type text/uri-list") echo 'file:///mnt/a%20b.pdf'; exit ;;
  "--no-newline --type image/png") ;;
  *) exit 1 ;;
esac
printf '\\211PNG\\000\\377'
""")
            helper.chmod(0o700)
            env = dict(PATH=directory + os.pathsep + os.defpath, WAYLAND_DISPLAY='wayland-test')
            output = subprocess.check_output(['sh', '-s'], env=env, input=rscp.CLIPBOARD_SCRIPT.encode())
            self.assertEqual(output, b'\x89PNG\x00\xff')

    def test_drops_share_one_tunnel_and_only_compress_text_batches(self):
        for files, compress in [(['a.txt', 'b.CSV'], True), (['a.txt', 'b.png'], False)]:
            command, actions = self.transfer(['--drop-batch', *files])
            self.assertEqual(actions, ['forward', 'cancel'])
            self.assertEqual(command[0], 'rsync')
            self.assertIn('--files-from=-', command)
            self.assertEqual('-oCompression=yes' in command[2], compress)
            for name in files:
                self.assertNotIn(name, command)

    def test_file_uses_allocated_port_and_cancels(self):
        command, actions = self.transfer(['~/Downloads/a file.pdf', 'result:name'])
        self.assertEqual(actions, ['forward', 'cancel'])
        self.assertEqual(command[:5], ['scp', '-F', '/dev/null', '-P', '34567'])
        self.assertEqual(command[-3:], ['--', 'localhost:~/Downloads/a\\ file.pdf', './result:name'])
        self.assertIn('-O', command)
        self.assertIn('StrictHostKeyChecking=accept-new', command)
        self.assertIn('ControlPath=none', command)

    def test_recursive_failure_preserves_status_and_cancels(self):
        command, actions = self.transfer(['-r', '~/my folder', '/tmp/destination'], status=7)
        self.assertEqual(command[-4:], ['-r', '--', 'localhost:~/my\\ folder', '/tmp/destination'])
        self.assertEqual(actions, ['forward', 'cancel'])

    def test_exception_cancels(self):
        _, actions = self.transfer(['file', '.'], error=OSError('scp failed'))
        self.assertEqual(actions, ['forward', 'cancel'])

    def test_manual_port_and_ipv6(self):
        command, actions = self.transfer(['file', '.'], {
            'ROPEN_PORT': '45678', 'ROPEN_HOST': '::1', 'ROPEN_USER': 'localuser'})
        self.assertEqual(actions, [])
        self.assertEqual(command[:5], ['scp', '-F', '/dev/null', '-P', '45678'])
        self.assertEqual(command[-2], 'localuser@[::1]:file')

    @unittest.skipUnless(shutil.which('scp'), 'OpenSSH scp required')
    def test_quoted_paths_with_real_scp(self):
        # Run the actual SCP protocol through a local shell instead of SSH.
        # This exercises the second shell parse without opening a connection.
        with tempfile.TemporaryDirectory(prefix='rscp-test-') as directory:
            root = Path(directory)
            fake_ssh = root / 'ssh'
            fake_ssh.write_text(
                '#!/usr/bin/env python3\nimport os, sys\n'
                'os.execl("/bin/sh", "sh", "-c", sys.argv[-1])\n')
            fake_ssh.chmod(0o700)
            destination = root / 'destination with spaces'
            destination.mkdir()
            source = root / 'Screenshot 2026-12-01 at 2.47.40\u202fPM.png'
            source.write_bytes(b'screenshot contents\x00\xff')
            path = str(source)
            shell_spellings = [
                shlex.quote(path),
                '"' + path + '"',
                path.replace(' ', '\\ '),
                shlex.quote(path.replace(' ', '\\ ')),
                shlex.quote(shlex.quote(path)),
                shlex.quote('"' + path + '"'),
            ]
            arguments = [(shlex.split(spelling)[0], source.name)
                         for spelling in shell_spellings]
            arguments.append(('~/' + source.name, source.name))
            arguments.append(("'~/" + source.name + "'", source.name))
            for name in ["a 'single' and \"double\" quote.png",
                         'literal * ? [x].png',
                         '$(touch INJECTED); touch INJECTED; #.png',
                         'back\\slash.png', r'two\\ space.png',
                         '한글 파일.png', '-leading dash.png']:
                special = root / name
                special.write_bytes(source.read_bytes())
                arguments.append((str(special), name))

            literal_backslash = root / 'literal\\ space.png'
            literal_backslash.write_bytes(source.read_bytes())
            arguments.append((shlex.quote(str(literal_backslash)), literal_backslash.name))

            for argument, expected_name in arguments:
                with self.subTest(argument=argument):
                    command, _ = self.transfer([argument, str(destination)])
                    command[1:1] = ['-S', str(fake_ssh)]
                    result = subprocess.run(
                        command, capture_output=True, timeout=10, cwd=root,
                        env={**os.environ, 'HOME': directory})
                    self.assertEqual(result.returncode, 0, result.stderr)
                    copied = list(destination.iterdir())
                    self.assertEqual(len(copied), 1)
                    self.assertEqual(copied[0].read_bytes(), source.read_bytes())
                    self.assertEqual(copied[0].name, expected_name)
                    copied[0].unlink()
                    self.assertFalse((root / 'INJECTED').exists())

    def test_home_and_leading_dash(self):
        self.assertEqual(rscp.quote_remote_path('~'), '~')
        self.assertEqual(rscp.quote_remote_path('~/'), '~/')
        self.assertEqual(rscp.quote_remote_path('~user/a file'), '~user/a\\ file')
        self.assertEqual(rscp.quote_remote_path('-file'), './-file')

    def test_empty_source_rejected(self):
        for path in ['', "''", '""']:
            with self.subTest(path=path), self.assertRaisesRegex(RuntimeError, 'empty'):
                rscp.quote_remote_path(path)

    def test_newline_source_rejected(self):
        with self.assertRaisesRegex(RuntimeError, 'newlines'):
            rscp.quote_remote_path('line\nbreak')


if __name__ == '__main__':
    unittest.main()
