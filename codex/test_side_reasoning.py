"""Exercise side chat model and effort selection in private tmux with a local mock provider."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if not self.path.endswith('/responses'):
            self.send_error(404)
            return
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        # Title generation also uses this endpoint. Identify the last user prompt.
        user = next(i for i in reversed(request['input']) if i.get('role') == 'user')
        prompt = user['content'][0]['text']
        self.server.requests[prompt] = request
        n = len(self.server.requests)
        answer = f'Answer-{prompt}' if prompt.startswith(('Parent-', 'Side-')) else 'Test title'
        response = dict(id=f'resp-{n}')
        events = [
            dict(type='response.created', response=response),
            dict(type='response.output_item.done', item=dict(
                type='message', role='assistant', id=f'msg-{n}',
                content=[dict(type='output_text', text=answer)])),
            dict(type='response.completed', response=dict(**response, usage=dict(
                input_tokens=10, output_tokens=4, total_tokens=14))),
        ]
        data = ''.join('data: ' + json.dumps(event) + '\n\n' for event in events).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def check(binary, root, server):
    home = root / '.codex'
    home.mkdir()
    url = f'http://127.0.0.1:{server.server_port}'
    config = home / 'config.toml'
    config.write_text(f"""
model = "gpt-6.3-astra"
model_provider = "mock"
model_reasoning_effort = "high"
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
    env = dict(HOME=str(root), CODEX_HOME=str(home), PATH=os.environ['PATH'],
               LANG='C.UTF-8', TERM='xterm-256color')

    def tmux(*args):
        return subprocess.check_output(
            ['tmux', '-S', str(root / 'socket'), '-f', '/dev/null', *args],
            cwd=root, env=env, text=True).rstrip()

    def screen():
        # 0.180 separates the model family and variant with a space.
        return re.sub(r'(GPT-\d+\.\d+) (Astra|Sol)\b', r'\1-\2', tmux('capture-pane', '-p'))

    def wait(text):
        for _ in range(90):
            if text in screen():
                return
            time.sleep(.1)
        raise AssertionError(f'Missing {text!r}\n{screen()}')

    def enter(text):
        tmux('send-keys', '-l', text)
        time.sleep(.15)
        tmux('send-keys', 'Enter')
        time.sleep(.35)

    def step(key, status):
        tmux('send-keys', key)
        wait(status)

    def ask(prompt, model, effort):
        enter(prompt)
        wait(f'Answer-{prompt}')
        request = server.requests[prompt]
        assert request['model'] == model, (prompt, request['model'])
        # Some providers keep a fixed request baseline and append effort updates.
        actual = request['reasoning']['effort']
        for item in request['input']:
            if item['type'] == 'configuration_update':
                actual = item['reasoning']['effort']
        assert actual == effort, (prompt, actual)
        print(prompt, model, effort)

    tmux('new-session', '-d', '-x', '190', '-y', '44', str(binary))
    try:
        wait('GPT-6.3-Astra high')
        ask('Parent-first', 'gpt-6.3-astra', 'high')
        enter('/side')
        wait('Side from main thread')
        enter('/model')
        wait('Changes apply only to this side chat.')
        tmux('send-keys', 'Down', 'Enter')
        wait('Select Reasoning Level for GPT-6.2-Sol')
        assert 'Persistent' not in screen()
        tmux('send-keys', 'Home', 'Enter')
        wait('GPT-6.2-Sol low')
        ask('Side-first', 'gpt-6.2-sol', 'low')
        enter('/model --reasoning=medium')
        wait('GPT-6.2-Sol medium')
        enter('/model --reasoning=persistent')
        wait("Reasoning level 'persistent' is unavailable")
        ask('Side-second', 'gpt-6.2-sol', 'medium')
        tmux('send-keys', 'C-_')
        wait('^/ for side')
        ask('Parent-again', 'gpt-6.3-astra', 'high')
        tmux('send-keys', 'C-_')
        time.sleep(.35)
        ask('Side-again', 'gpt-6.2-sol', 'medium')
        step('M-,', 'GPT-6.2-Sol low')
        ask('Side-shortcut', 'gpt-6.2-sol', 'low')
        # Cross a model boundary in both directions, in the order of the picker above.
        step('M-,', 'GPT-6.3-Astra max')
        ask('Side-previous', 'gpt-6.3-astra', 'max')
        step('M-.', 'GPT-6.2-Sol low')
        ask('Side-next', 'gpt-6.2-sol', 'low')
        enter('/model gpt-6.2-astra --reasoning=high')
        wait('GPT-6.2-Astra high')
        ask('Side-typed', 'gpt-6.2-astra', 'high')
        tmux('send-keys', 'C-_')
        wait('^/ for side')
        ask('Parent-last', 'gpt-6.3-astra', 'high')
        step('M-.', 'GPT-6.3-Astra xhigh')
        step('M-.', 'GPT-6.3-Astra max')
        step('M-.', 'GPT-6.2-Sol low')
        ask('Parent-next', 'gpt-6.2-sol', 'low')
        step('M-,', 'GPT-6.3-Astra max')
        ask('Parent-previous', 'gpt-6.3-astra', 'max')
        tmux('send-keys', 'C-_')
        time.sleep(.35)
        ask('Side-still', 'gpt-6.2-astra', 'high')
        assert 'model = "gpt-6.3-astra"' in config.read_text()
        assert 'model_reasoning_effort = "high"' in config.read_text()
    finally:
        tmux('kill-server')


if __name__ == '__main__':
    with ThreadingHTTPServer(('127.0.0.1', 0), Model) as server:
        server.requests = {}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        with tempfile.TemporaryDirectory(prefix='side-test-') as directory:
            check(Path(sys.argv[1]).resolve(strict=True), Path(directory), server)
        server.shutdown()
