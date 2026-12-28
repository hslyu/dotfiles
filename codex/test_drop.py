"""Exercise SSH file drops and Ctrl+V with a fake transport and an offline chat."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from PIL import Image
from test_focus import transcript


def check(binary, root):
    thread = transcript(root)
    commands = root / '.local/bin'
    commands.mkdir(parents=True)
    receiver = commands / 'rdrop'
    receiver.symlink_to(Path.home() / '.local/bin/rdrop')
    fake = commands / 'rscp'
    fake.write_text('''#!/bin/sh
set -eu
if [ "$1" = --clipboard-png ]; then
  test -z "${DISPLAY:-}" && test -z "${WAYLAND_DISPLAY:-}" || exit 1
  sleep 0.25
  exec cat "$HOME/client/screenshot.png"
fi
test "$1" = --drop-batch
shift
for file in "$@"; do
  mkdir -p "$(dirname "$file")"
  cp "$HOME/client/${file##*/}" "$file"
done
''')
    fake.chmod(0o700)
    client = root / 'client'
    client.mkdir()
    (client / 'paper.pdf').write_bytes(b'test document')
    Image.new('RGB', (32, 32), 'navy').save(client / 'Plot 1.png')
    (client / 'LICENSE').write_bytes(b'no extension')
    (client / 'raw.xyz').write_bytes(b'\0\xff')
    Image.new('RGB', (64, 24), 'orange').save(client / 'screenshot.png')
    tmp = root / 'tmp'
    tmp.mkdir()
    env = dict(HOME=str(root), CODEX_HOME=str(root / '.codex'), TMPDIR=str(tmp),
               USER='fixture', SSH_CONNECTION='127.0.0.1 22 127.0.0.1 22',
               PATH=os.environ['PATH'], TERM='xterm-256color', LANG='C.UTF-8')

    def tmux(*args):
        return subprocess.check_output(['tmux', '-S', str(root / 'socket'), '-f', '/dev/null', *args],
                                       env=env, cwd=root, text=True).strip()

    def wait(text):
        for _ in range(100):
            screen = tmux('capture-pane', '-p')
            if text in screen:
                return
            time.sleep(.1)
        raise AssertionError(screen)

    tmux('new-session', '-d', '-x', '140', '-y', '44', str(binary), 'resume', thread)
    try:
        wait('After')
        pid = tmux('display-message', '-p', '#{pane_pid}')
        folder = root / '.cache/rdrop' / f'session-{pid}'
        tmux('set-buffer', r'/Users/fixture/Plot\ 1.png /Users/fixture/paper.pdf')
        tmux('paste-buffer', '-p')
        wait('paper.pdf')
        image, = folder.glob('codex-clipboard-*.png')
        assert image.read_bytes() == (client / 'Plot 1.png').read_bytes()
        assert not (folder / 'Plot 1.png').exists()
        assert not list(tmp.glob('codex-clipboard-*'))
        doc = folder / 'paper.pdf'
        assert doc.read_bytes() == (client / 'paper.pdf').read_bytes()
        tmux('set-buffer', r"/home/fixture/Pictures/Plot\ 1.png '/mnt/USB Drive/LICENSE' file:///scratch/raw.xyz")
        tmux('paste-buffer', '-p')
        wait('raw.xyz')
        images = list(folder.glob('codex-clipboard-*.png'))
        assert len(images) == 2 and all(p.read_bytes() == image.read_bytes() for p in images)
        for name in ('LICENSE', 'raw.xyz'):
            assert (folder / name).read_bytes() == (client / name).read_bytes()

        tmux('send-keys', 'C-v')
        # A Wayland reader can briefly take focus from the terminal.
        time.sleep(.1)
        tmux('send-keys', '-l', '\x1b[O')
        tmux('send-keys', '-l', '\x1b[I')
        wait('[Image #3]')
        staged, = tmp.glob('codex-clipboard-*.png')
        assert staged.read_bytes() == (client / 'screenshot.png').read_bytes()
        (client / 'screenshot.png').write_bytes(b'no image')
        time.sleep(.3)
        tmux('send-keys', 'C-v')
        wait('copy a screenshot on the SSH client first')
        assert list(tmp.glob('codex-clipboard-*.png')) == [staged]
        for path in folder.iterdir():
            os.utime(path, (1, 1))
        subprocess.run([receiver, '--cleanup'], env=env, check=True)
        assert image.exists() and doc.exists()
    finally:
        subprocess.run(['tmux', '-S', str(root / 'socket'), 'kill-server'], check=False, env=env)
    for _ in range(60):
        if not Path('/proc', pid).exists():
            break
        time.sleep(.1)
    subprocess.run([receiver, '--cleanup'], env=env, check=True)
    assert not folder.exists()
    assert (client / 'Plot 1.png').exists() and (client / 'paper.pdf').exists()
    print('Verified Mac and Linux drops, binary files, Ctrl+V without a display and cache cleanup.')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='codex-drop-') as directory:
        check(Path(sys.argv[1]).resolve(strict=True), Path(directory))
