"""Exercise the BUD browser and SSH connector with a local model fixture."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import Request, urlopen
from urllib.parse import urlencode
from urllib.error import URLError

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target/release/bud"
ORIGIN = "http://127.0.0.1:3210"


class Model(BaseHTTPRequestHandler):
    def send_json(self, payload):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        try:
            self.wfile.write(json.dumps(payload).encode())
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        self.send_json({"data": [{"id": "fixture", "name": "Fixture model"}]})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if "advisory sub-agent" in body["messages"][0]["content"]:
            assert "Inspect this fixture project" in body["messages"][1]["content"]
            self.send_json({"choices": [{"message": {"content": "Check the second fixture."}}]})
            return
        assert body["stream"] is True
        assert [tool["function"]["name"] for tool in body["tools"]] == ["project_tool"]
        messages = body["messages"]
        note = "\n".join(str(message.get("content", "")) for message in messages if message["role"] == "user")
        if "after completion" in note:
            action = {"operation": "finish", "summary": "Follow-up completed."}
            text = "I received the follow-up after completion."
        elif any(message["role"] == "tool" for message in messages) and any(message.get("content") == "fixture contents\n" for message in messages):
            action = {"operation": "finish", "summary": "The project file was inspected."}
            text = "Inspection complete."
        elif "read the fixture" in note or messages[1]["content"] == "Automatic project fixture":
            action = {"operation": "read", "path": "fixture.txt"}
            text = "Reading the selected project file."
        else:
            # The browser must be able to send a follow-up while this request is pending.
            threading.Event().wait(30)
            return
        call = {"index": 0, "id": "fixture-" + action["operation"],
                "function": {"name": "project_tool", "arguments": json.dumps(action)}}
        batch = action["operation"] == "read" and "read the fixture" in note
        calls = [call, {**call, "index": 1, "id": "extra", "function": {
            "name": "project_tool", "arguments": json.dumps({"operation":"read","path":"second.txt"})
        }}] if batch else [call]
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def frame(delta):
            self.wfile.write(("data: " + json.dumps({"choices": [{"delta": delta}]}) + "\n\n").encode())
            self.wfile.flush()

        frame({"content": text})
        if batch:
            marker = fixture_root / "saw-stream"
            deadline = time.monotonic() + 15
            while not marker.exists() and time.monotonic() < deadline:
                time.sleep(.05)
            assert marker.exists(), "Browser never displayed the partial response"
        frame({"tool_calls": calls})
        self.wfile.write(b"data: [DONE]\n\n")

    def log_message(self, *_):
        pass


def start(env, *args):
    return subprocess.Popen(args, env=env)


def request_connection():
    values = {"host": "localhost", "user": "fixture", "port": "22", "key": "", "action": "connect"}
    request = Request("http://127.0.0.1:3211/", data=urlencode(values).encode(),
                      headers={"Origin": "http://127.0.0.1:3211"})
    with urlopen(request, timeout=5) as response:
        assert response.status == 200


def wait_http(url):
    for _ in range(100):
        try:
            with urlopen(url, timeout=0.5):
                return
        except (URLError, TimeoutError):
            time.sleep(0.1)
    raise RuntimeError(f"Service is unavailable at {url}")


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    fixture_root = root
    model = ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    project = root / "project"
    project.mkdir()
    (project / "fixture.txt").write_text("fixture contents\n")
    (project / "second.txt").write_text("second contents\n")
    codex = root / "fake-codex"
    codex.write_text("""#!/bin/bash
set -eu
test -z "${BUD_GMAIL_REFRESH_TOKEN:-}"
prompt=$(/usr/bin/cat)
test "$prompt" = "Run the isolated Codex fixture"
touch codex-marker
printf '%s\\n' '{"type":"item.completed","item":{"type":"agent_message","text":"Codex fixture finished."}}'
""")
    codex.chmod(0o700)
    sandbox_logs = root / "codex-sandbox.log"
    sandbox = root / "codex-sandbox"
    sandbox.write_text(f'''#!/bin/bash
exec /usr/bin/bwrap "$@" 2>>{sandbox_logs}
''')
    sandbox.chmod(0o700)
    codex_home = root / "codex-home"
    codex_home.mkdir()
    config = root / "desk.toml"
    config.write_text(f'''origin="{ORIGIN}"
bind="127.0.0.1:3210"
owner_email="owner@example.test"
workspace_root="{root}/workspaces"
[[providers]]
id="fixture"
name="Fixture"
base="http://127.0.0.1:{model.server_port}/v1"
[native]
bubblewrap="/usr/bin/bwrap"
[codex]
binary="{codex}"
bubblewrap="{sandbox}"
codex_home="{codex_home}"
path="/usr/bin:/bin"
desktop=false
[verify]
command=["/usr/bin/test","-f","codex-marker"]
''')
    password = subprocess.check_output([BINARY, "hash-password"], input=b"browser-fixture-password")
    env = {**os.environ, "DESK_CONFIG": str(config), "DESK_PASSWORD_HASH": password.decode().strip(),
           "BUD_SETTINGS_KEY": "12" * 32, "BUD_GMAIL_REFRESH_TOKEN": "fixture-private-value", "BUD_FIXTURE_PROJECT": str(project), "BUD_FIXTURE_ROOT": str(root)}
    processes = []
    try:
        # Fake OpenSSH transparently proxies port 3210 while the actual BUD web service
        # starts on a different backend port. The delay exceeds the old two-second wait.
        fake = root / "ssh"
        fake.write_text("""#!/usr/bin/env python3
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import time, urllib.request
from pathlib import Path
with Path(__file__).with_name("ssh-launches").open("a") as launches:
    launches.write("started\\n")
while not Path(__file__).with_name("browser-ready").exists():
    time.sleep(.05)
time.sleep(3)
class Tunnel(BaseHTTPRequestHandler):
    def do_GET(self):
        try:
            req = urllib.request.Request('http://127.0.0.1:13210' + self.path,
                                         headers={'Host': '127.0.0.1:3210'})
            with urllib.request.urlopen(req) as response:
                body = response.read()
                self.send_response(200)
                self.send_header('Content-Type', response.headers['Content-Type'])
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        except OSError:
            self.send_error(502)
ThreadingHTTPServer(('127.0.0.1', 3210), Tunnel).serve_forever()
""")
        fake.chmod(0o700)
        connector = root / "bud-connect.py"
        shutil.copyfile(ROOT / "tools/bud-connect.py", connector)
        (root / "destination").write_text("fixture@localhost\n")
        connector_env = {**env, "PATH": str(root) + os.pathsep + env["PATH"]}
        processes.append(start(connector_env, sys.executable, connector))
        wait_http("http://127.0.0.1:3211/")
        request_connection()
        # The connector browser check uses the actual BUD HTML behind the delayed tunnel.
        config.write_text(config.read_text().replace('bind="127.0.0.1:3210"', 'bind="127.0.0.1:13210"'))
        web = start(env, BINARY, "web")
        processes.append(web)
        subprocess.run(["node", ROOT / "tests/browser-smoke.cjs", "connect"], env=env, check=True)
        assert (root / "ssh-launches").read_text().splitlines() == ["started"]
        processes[0].send_signal(signal.SIGINT)
        processes[0].wait(timeout=10)
        web.terminate()
        web.wait(timeout=10)
        config.write_text(config.read_text().replace('bind="127.0.0.1:13210"', 'bind="127.0.0.1:3210"'))
        processes.append(start(env, BINARY, "web"))
        wait_http(ORIGIN)
        reused = start(connector_env, sys.executable, connector)
        processes.append(reused)
        wait_http("http://127.0.0.1:3211/")
        request_connection()
        subprocess.run(["node", ROOT / "tests/browser-smoke.cjs", "reuse"], env=env, check=True)
        reused.send_signal(signal.SIGINT)
        reused.wait(timeout=10)
        wait_http(ORIGIN)
        assert (root / "ssh-launches").read_text().splitlines() == ["started"]
        print("Reused local port 3210 without launching SSH and left its listener running.")
        processes.append(start(env, BINARY, "worker"))
        subprocess.run(["node", ROOT / "tests/browser-smoke.cjs", "run"], env=env, check=True)
    finally:
        if sandbox_logs.exists():
            print(sandbox_logs.read_text(), flush=True)
        for process in processes:
            if process.poll() is None:
                process.send_signal(signal.SIGINT if process is processes[0] else signal.SIGTERM)
                process.wait(timeout=10)
