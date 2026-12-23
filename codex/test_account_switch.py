"""Check account switching with a mock provider and isolated homes in private tmux."""
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from test_side_reasoning import Model


class PausedModel(Model):
    def do_POST(self):
        data = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        if b'Parent-wait' in data and not self.server.resume.is_set():
            self.server.started.set()
            self.server.resume.wait(20)
        self.rfile = io.BytesIO(data)
        super().do_POST()


def check(binary, launcher, root, server, auto=False, rebalance=False, draft=False):
    home = root / '.codex'
    other = home / 'accounts/other'
    other.mkdir(parents=True)
    (home / '.shared-history').touch()
    (home / 'accounts/.default').write_text('"first"')
    # Let the launcher fingerprint both logins without real credentials.
    (home / 'auth.json').write_text('{}')
    (other / 'auth.json').write_text('{}')
    url = f'http://127.0.0.1:{server.server_port}'
    (home / 'config.toml').write_text(f"""
model = "gpt-6.3-astra"
model_provider = "mock"
approval_policy = "never"
sandbox_mode = "read-only"
check_for_update_on_startup = false
chatgpt_base_url = "{url}"
[features]
daemon_auto_start = false
[model_providers.mock]
name = "Local test"
base_url = "{url}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
[projects."{root}"]
trust_level = "trusted"
""")
    (other / 'config.toml').symlink_to(home / 'config.toml')
    lib = root / '.local/share/codex-inline'
    lib.mkdir(parents=True)
    shutil.copy2(launcher, lib / 'launcher')
    commands = root / '.local/bin'
    commands.mkdir()
    (commands / 'codex').symlink_to(lib / 'launcher')
    native = commands / 'codex-native'
    native.write_text('''#!/usr/bin/env python3
import json, os, sys, time
account = "other" if os.environ["CODEX_HOME"].endswith("/other") else "first"
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg: continue
    result = {}
    if msg["method"] == "account/read":
        result = {"account": {"type":"chatgpt","email":account+"@example.org","planType":"test"}}
    if msg["method"] == "account/rateLimits/read":
        winner = os.environ["MORE_CAPACITY"]
        root = os.environ["HOME"]
        if os.path.exists(os.path.join(root, "changed")):
            winner = "other"
        with open(os.path.join(root, "calls"), "a") as calls:
            print(account, file=calls)
        if os.path.exists(os.path.join(root, "hold")):
            open(os.path.join(root, "checking"), "w").close()
            for _ in range(300):
                if not os.path.exists(os.path.join(root, "hold")):
                    break
                time.sleep(.05)
        result = {"ordinaryUsageAllowed":True,"rateLimits":{"primary":{
            "usedPercent": 20 if account == winner else 91,
            "windowDurationMins":300}}}
    print(json.dumps({"id":msg["id"],"result":result}), flush=True)
''')
    native.chmod(0o700)
    active = root / '.cache/codex-inline/active'
    active.mkdir(parents=True)
    version = json.loads((binary.parents[1] / 'codex-package.json').read_text())['version']
    (root / '.local/package.json').write_text(json.dumps(dict(version=version)))
    (active / f'codex-{version}').symlink_to(binary)
    (active / 'current').symlink_to(f'codex-{version}')
    env = dict(HOME=str(root), PATH=os.environ['PATH'], TERM='xterm-256color', LANG='C.UTF-8',
               MORE_CAPACITY='first' if auto else 'other')

    def tmux(*args):
        return subprocess.check_output(['tmux', '-S', str(root / 'socket'), '-f', '/dev/null', *args],
                                       env=env, cwd=root, text=True).rstrip()

    def screen():
        return tmux('capture-pane', '-p')

    def wait(text):
        for _ in range(120):
            if text in screen():
                return
            time.sleep(.1)
        raise AssertionError(f'Missing {text!r}\n{screen()}')

    def enter(text):
        tmux('send-keys', '-l', text)
        time.sleep(.35)
        tmux('send-keys', 'Enter')

    def account():
        pid = tmux('display-message', '-p', '#{pane_pid}')
        if auto:
            pid = Path(f'/proc/{pid}/task/{pid}/children').read_text().split()[0]
        entries = Path(f'/proc/{pid}/environ').read_bytes().split(b'\0')
        current = next(x.split(b'=', 1)[1].decode() for x in entries if x.startswith(b'CODEX_HOME='))
        return str(Path(current).resolve())

    snapshot = root / '.cache/codex-inline/balance/usage.json'
    hold = root / 'hold'

    def wait_for_probe():
        for _ in range(100):
            if (root / 'checking').exists():
                return
            time.sleep(.05)
        raise AssertionError('background refresh never started')

    def check_refresh():
        wait_for_probe()
        # A slow refresh must not hold up resume, another usage listing or
        # the next answer. Concurrent refresh requests share a single probe.
        calls = (root / 'calls').read_text()
        for flag in ('--json', '--refresh-cache'):
            subprocess.run([commands / 'codex', 'accounts', flag], env=env, cwd=root,
                           check=True, capture_output=True, timeout=2)
        assert (root / 'calls').read_text() == calls
        assert hold.exists()
        hold.unlink()
        for _ in range(80):
            if snapshot.stat().st_mtime_ns > before_switch:
                return
            time.sleep(.05)
        raise AssertionError('background refresh did not publish a snapshot')

    def check_stale_read():
        nonlocal before_switch
        # A first run may persist TUI preferences, invalidating startup's
        # config stamp. Warm the cache against the resulting configuration.
        subprocess.run([commands / 'codex', 'accounts', '--json'], env=env, cwd=root,
                       check=True, capture_output=True, timeout=5)
        data = json.loads(snapshot.read_text())
        data['checked'] -= 120
        snapshot.write_text(json.dumps(data))
        before_switch = snapshot.stat().st_mtime_ns
        hold.touch()
        result = subprocess.run([commands / 'codex', 'accounts', '--json'], env=env, cwd=root,
                                check=True, capture_output=True, timeout=2)
        assert [a['remaining'] for a in json.loads(result.stdout)] == [80, 9]
        check_refresh()
        (root / 'checking').unlink()

    selector = [] if auto else ['--account', 'first']
    tmux('new-session', '-d', '-x', '130', '-y', '40',
         str(commands / 'codex'), *selector, '--no-daemon')
    try:
        wait('GPT-6.3')
        time.sleep(1)
        if auto and not rebalance:
            check_stale_read()
        if rebalance:
            assert account() == str(home)
            (root / 'changed').touch()
            if draft:
                snapshot.unlink()  # force a slow cold check
            else:
                subprocess.run([commands / 'codex', 'accounts', '--refresh'], env=env, cwd=root,
                               check=True, capture_output=True, timeout=5)
                before_switch = snapshot.stat().st_mtime_ns
            hold.touch()
        enter('Parent-original')
        wait('Answer-Parent-original')
        if draft:
            wait_for_probe()
            tmux('send-keys', '-l', 'keep this draft')
            wait('keep this draft')
            hold.unlink()
            leases = snapshot.with_name('assigned.json')
            for _ in range(50):
                if leases.exists():
                    break
                time.sleep(.1)
            assert 'other' in json.loads(leases.read_text())
            time.sleep(.5)
            assert account() == str(home) and 'keep this draft' in screen()
            print('Verified typing during the usage check cancels automatic switching.')
            return
        time.sleep(.5)
        saved, = (home / 'sessions').rglob('*.jsonl')
        if rebalance:
            for _ in range(120):
                if account() == str(other):
                    break
                time.sleep(.1)
            assert account() == str(other), screen()
            time.sleep(1)
            wait('Answer-Parent-original')
            enter('Parent-next')
            wait('Answer-Parent-next')
            assert 'Answer-Parent-original' in json.dumps(server.requests['Parent-next']['input'])
            assert list((home / 'sessions').rglob('*.jsonl')) == [saved]
            assert 'Parent-next' in saved.read_text()
            assert account() == str(other)
            check_refresh()
            print('Verified cached automatic switch, background refresh on changed usage and next-turn context.')
            return
        assert account() == str(home)
        enter('/accounts')
        wait('80% left')
        assert '9% left' in screen(), screen()
        assert 'Enter resumes' in screen(), screen()
        tmux('send-keys', 'Escape')
        time.sleep(.3)
        assert account() == str(home)
        enter('Parent-wait')
        assert server.started.wait(5)
        enter('/accounts')
        wait('Finish active work')
        tmux('send-keys', 'End', 'Enter', 'Escape')
        time.sleep(.3)
        assert account() == str(home)
        server.resume.set()
        wait('Answer-Parent-wait')
        time.sleep(.5)
        enter('/accounts')
        wait('80% left')
        assert 'Enter resumes' in screen(), screen()
        before_switch = snapshot.stat().st_mtime_ns
        hold.touch()
        tmux('send-keys', 'End', 'Enter')
        for _ in range(120):
            if account() == str(other):
                break
            time.sleep(.1)
        assert account() == str(other), screen()
        time.sleep(1)
        wait('Answer-Parent-original')
        enter('Parent-next')
        wait('Answer-Parent-next')
        sent = json.dumps(server.requests['Parent-next']['input'])
        assert 'Parent-original' in sent and 'Answer-Parent-original' in sent
        assert list((home / 'sessions').rglob('*.jsonl')) == [saved]
        assert 'Parent-next' in saved.read_text()
        enter('/accounts')
        wait('80% left')
        assert (screen().index('80% left') < screen().index('9% left')) == (not auto)
        check_refresh()
        print('Verified background refresh, usage, cancellation, active turn guard, changed home, same rollout and next-turn context.')
    finally:
        hold.unlink(missing_ok=True)
        server.resume.set()
        subprocess.run(['tmux', '-S', str(root / 'socket'), 'kill-server'], check=False, env=env)


if __name__ == '__main__':
    with ThreadingHTTPServer(('127.0.0.1', 0), PausedModel) as server:
        server.requests = {}
        server.started = threading.Event()
        server.resume = threading.Event()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        draft = '--draft' in sys.argv[3:]
        rebalance = draft or '--rebalance' in sys.argv[3:]
        with tempfile.TemporaryDirectory(prefix='codex-switch-') as temp:
            check(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True),
                  Path(temp), server, auto='--auto' in sys.argv[3:] or rebalance,
                  rebalance=rebalance, draft=draft)
        server.shutdown()
