"""Exercise the patched CLI through a private tmux server and a WezTerm-like PTY."""
import fcntl
import json
import os
from pathlib import Path
import shlex
import struct
import subprocess
import sys
import tempfile
import termios
import time
import uuid

import pexpect


def transcript(root):
    home = root / '.codex'
    day = home / 'sessions/2026/01/03'
    day.mkdir(parents=True)
    (home / 'config.toml').write_text("""
model = "gpt-5.4"
model_provider = "fixture"
approval_policy = "never"
sandbox_mode = "read-only"
check_for_update_on_startup = false
[features]
daemon_auto_start = false
[model_providers.fixture]
name = "offline"
base_url = "http://127.0.0.1:1/v1"
wire_api = "responses"
""")
    thread = str(uuid.uuid4())
    stamp = '2026-01-03T01:02:03Z'
    text = r"""Before

\[
\begin{aligned}
J(X)&=\mathbb E[R(X)]\\
&\approx\frac1D\sum_{d=1}^D R_d(X).
\end{aligned}
\tag{16}
\]

Between

$$y^2$$

After"""
    rows = [
        ('session_meta', dict(id=thread, timestamp=stamp, cwd=str(root), originator='codex',
                              cli_version='0.179.0', source='cli', model_provider='fixture')),
        ('response_item', dict(type='message', role='user', content=[dict(type='input_text', text='Math')])),
        ('event_msg', dict(type='user_message', message='Math', kind='plain')),
        ('response_item', dict(type='message', role='assistant', phase='final_answer',
                               content=[dict(type='output_text', text=text)])),
        ('event_msg', dict(type='agent_message', message=text, phase='final_answer')),
    ]
    path = day / f'rollout-2026-01-03T01-02-03-{thread}.jsonl'
    path.write_text(''.join(json.dumps(dict(type=k, payload=p, timestamp=stamp)) + '\n'
                            for k, p in rows))
    return thread


def check(binary, root):
    thread = transcript(root)
    env = dict(HOME=str(root), PATH=os.environ['PATH'], TERM='xterm-256color', LANG='C.UTF-8',
               CODEX_HOME=str(root / '.codex'), XDG_CACHE_HOME=str(root / 'cache'),
               CODEX_MANAGED_BY_NPM='1', CODEX_INLINE_MEDIA='1',
               CODEX_INLINE_RENDERER=str(Path(__file__).resolve().parent / 'inline/render.py'))
    terminfo = Path.home() / '.local/share/terminfo'
    if terminfo.is_dir():
        env['TERMINFO'] = str(terminfo)
    conf = root / 'tmux.conf'
    conf.write_text("""set -g focus-events on
set -g allow-passthrough all
set -s input-buffer-size 33554432
set -g default-terminal tmux-256color
set -g status off
set -as terminal-features ',xterm*:sixel'
""")
    tmux = ['tmux', '-S', str(root / 'socket')]

    def command(*args):
        return subprocess.check_output(tmux + list(args), env=env, cwd=root).decode().strip()

    def capture(label, seconds):
        end = time.monotonic() + seconds
        data = bytearray()
        while time.monotonic() < end:
            try:
                data.extend(child.read_nonblocking(65536, timeout=max(0, end - time.monotonic())))
            except pexpect.TIMEOUT:
                break
        actions = {key: data.count(f'_Ga={key},'.encode()) for key in 'tpdq'}
        print(label, actions)
        return actions

    args = tmux[1:] + ['-f', str(conf), 'new-session', '-s', 'focus', 'sleep 60']
    child = pexpect.spawn('tmux', args, env=env, cwd=root, dimensions=(44, 150), timeout=10)
    try:
        child.delaybeforesend = 0.002
        fcntl.ioctl(child.child_fd, termios.TIOCSWINSZ, struct.pack('HHHH', 44, 150, 1200, 704))
        child.expect_exact(b'\x1b[>q')
        child.send(b'\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b[?65;4;6;22c\x1b[>0;0;0c\x1b[I')
        capture('startup', 0.25)
        command('respawn-pane', '-k', '-t', 'focus:0', shlex.join([str(binary), 'resume', thread]))
        child.expect_exact(b'_Ga=q,')
        child.send(f'\x1b_Gi={0xCD180001};OK\x1b\\'.encode())
        child.expect_exact(b'_Ga=p,')
        child.expect_exact(b'_Ga=p,')
        capture('settle', 0.7)

        # The tmux window remains visible throughout external app switches.
        child.send(b'\x1b[O')
        blur = capture('blur', 1.2)
        flags = command('display-message', '-p', '#{client_flags}')
        assert 'focused' not in flags.split(','), flags
        child.send(b'\x1b[I')
        focus = capture('return', 0.4)
        for _ in range(5):
            child.send(b'\x1b[O')
            time.sleep(0.05)
            child.send(b'\x1b[I')
            time.sleep(0.05)
        rapid = capture('rapid', 0.35)

        # A real window switch must still hide both formulas and reuse their IDs.
        command('new-window', '-t', 'focus:1', 'sleep 30')
        hidden = capture('hidden', 0.8)
        command('select-window', '-t', 'focus:0')
        restored = capture('restored', 0.6)
        assert not any(blur.values()), blur
        assert not rapid['d'] and not rapid['t'], rapid
        assert hidden['d'] == 2 and not hidden['p'], hidden
        for result in (focus, restored):
            assert result['p'] >= 2 and not result['t'] and not result['d'], result
    finally:
        subprocess.run(tmux + ['kill-server'], env=env, cwd=root, check=False)
        child.close(force=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(prefix='codex-focus-') as directory:
        check(Path(sys.argv[1]).resolve(strict=True), Path(directory))
