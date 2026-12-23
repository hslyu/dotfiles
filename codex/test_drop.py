"""Exercise Mac image and document drops with a fake transport and an offline chat."""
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
test "$1" = --drop-batch
shift
for file in "$@"; do
  mkdir -p "$(dirname "$file")"
  cp "$HOME/mac/${file##*/}" "$file"
done
''')
    fake.chmod(0o700)
    mac = root / 'mac'
    mac.mkdir()
    (mac / 'paper.pdf').write_bytes(b'test document')
    Image.new('RGB', (32, 32), 'navy').save(mac / 'Plot 1.png')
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
        assert image.read_bytes() == (mac / 'Plot 1.png').read_bytes()
        assert not (folder / 'Plot 1.png').exists()
        assert not list(tmp.glob('codex-clipboard-*'))
        doc = folder / 'paper.pdf'
        assert doc.read_bytes() == (mac / 'paper.pdf').read_bytes()
        for path in [image, doc]:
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
    assert (mac / 'Plot 1.png').exists() and (mac / 'paper.pdf').exists()
    print('Verified image and document cache paths, live protection, expiration and original files.')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='codex-drop-') as directory:
        check(Path(sys.argv[1]).resolve(strict=True), Path(directory))
