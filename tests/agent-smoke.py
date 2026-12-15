"""Integration smoke test with the real pinned BUD Agent server and a loopback model."""
import base64
import http.cookiejar
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.request import HTTPCookieProcessor, Request, build_opener

BUD = Path(os.environ["BUD_BINARY"]).resolve()
OPENCODE = Path(os.environ["BUD_AGENT_BINARY"]).resolve()
SECRET = "fixture-runtime-password"
ANSWER = "Fixture reply from the BUD Agent runtime."
GUIDANCE = "Fixture root AGENTS guidance marker"
SENTINEL = "fixture-file-content-only-readable-through-the-tool"
MODEL = "fixture"


class Provider(BaseHTTPRequestHandler):
    def do_GET(self):
        assert self.path == "/v1/models"
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps({"data": [{
            "id": MODEL, "name": "Fixture", "context_length": 32768,
            "max_output_tokens": 4096, "supported_parameters": ["tools"],
        }]}).encode())

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert request["model"] == MODEL
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        messages = request["messages"]
        if "Check the attached fixture" in json.dumps(messages):
            assert GUIDANCE in json.dumps(messages), "Workspace root AGENTS.md was not loaded"
        if "Exercise provider discovery." in json.dumps(messages):
            assert self.headers.get("Authorization") == "Bearer private-fixture-key"
            frames = [({"role": "assistant", "content": "Discovered and used the fixture provider."}, None), ({}, "stop")]
        elif "Exercise the configured model fallback." in json.dumps(messages):
            frames = [({"role": "assistant", "content": "Completed using the default fixture model."}, None), ({}, "stop")]
        elif any(message["role"] == "tool" for message in messages):
            assert SENTINEL in json.dumps(messages), messages
            frames = [({"role": "assistant", "content": ANSWER}, None), ({}, "stop")]
        else:
            names = [tool["function"]["name"] for tool in request["tools"]]
            assert "read" in names, names
            tool_call = {"index": 0, "id": "call_bud_fixture_read", "type": "function",
                         "function": {"name": "read", "arguments": json.dumps({"path": "fixture.txt"})}}
            frames = [({"role": "assistant", "tool_calls": [tool_call]}, None), ({}, "tool_calls")]
        for delta, finish in frames:
            frame = {"id": "model-fixture", "object": "chat.completion.chunk",
                     "model": MODEL, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(f"data: {json.dumps(frame)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")

    def log_message(self, *_):
        pass


def unused_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def call(client, base, path, body=None, basic=False, method=None):
    headers = {"Content-Type": "application/json", "Origin": base}
    if basic:
        headers["Authorization"] = "Basic " + base64.b64encode(f"opencode:{SECRET}".encode()).decode()
    request = Request(base + path, data=None if body is None else json.dumps(body).encode(),
                      headers=headers, method=method)
    with client.open(request, timeout=5) as response:
        if response.headers.get_content_type() == "application/json":
            return json.load(response)
        return response.read()


def wait(action):
    for _ in range(160):
        try:
            result = action()
            if result:
                return result
        except (URLError, ConnectionError, TimeoutError):
            pass
        time.sleep(.25)
    raise RuntimeError("Timed out waiting for the BUD/BUD Agent fixture")


def stop(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


with tempfile.TemporaryDirectory(prefix="bud-agent-") as temp:
    root = Path(temp)
    projects = root / "projects"
    project = root / "separate workspace" / "app"
    project.mkdir(parents=True)
    (project / "fixture.txt").write_text(SENTINEL + "\n")
    (project / "AGENTS.md").write_text(GUIDANCE + "\n")
    home_skill = root / ".agents" / "skills" / "fixture-home"
    home_skill.mkdir(parents=True)
    (home_skill / "SKILL.md").write_text("---\nname: fixture-home\ndescription: Home fixture skill\n---\nFixture instructions.\n")
    other = projects / "other"
    other.mkdir(parents=True)
    attached = other / "notes file.txt"
    attached.write_text("Sibling project attachment.\n")
    (root / "outside.txt").write_text("Outside the approved root.\n")
    (root / "config" / "opencode").mkdir(parents=True)
    model = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    model_url = f"http://127.0.0.1:{model.server_port}/v1"
    runtime_port, bud_port = unused_port(), unused_port()
    runtime_url = f"http://127.0.0.1:{runtime_port}"
    bud_url = f"http://127.0.0.1:{bud_port}"
    config = root / "desk.toml"
    config.write_text(f'''origin="{bud_url}"
bind="127.0.0.1:{bud_port}"
owner_email="fixture@example.test"
workspace_root="{root}/workspaces"
[agent_runtime]
url="{runtime_url}"
project_root="{projects}"
allow_selected_projects=true
[[providers]]
id="fixture"
name="Fixture"
base="{model_url}"
[[providers]]
id="fixture-discovery"
name="Discovered Fixture"
base="{model_url}"
key_env="BUD_FIXTURE_DISCOVERY_KEY"
''')
    provider = {"package": "@opencode/ai/providers/openai-compatible",
                "settings": {"apiKey": "local-fixture", "baseURL": model_url},
                "models": {MODEL: {"name": "Fixture", "capabilities": {"tools": True},
                                   "limit": {"context": 32768, "output": 4096}}}}
    runtime_config = {"update": "disable", "providers": {"fixture": provider},
                      "permissions": [{"action": "read", "resource": "*", "effect": "ask"}],
                      "model": "fixture/fixture"}
    runtime_env = {"PATH": os.environ["PATH"], "HOME": str(root),
                   **{f"XDG_{key}_HOME": str(root / key.lower()) for key in ("CACHE", "CONFIG", "DATA", "STATE")},
                   "OPENCODE_PASSWORD": SECRET, "OPENCODE_CONFIG_CONTENT": json.dumps(runtime_config)}
    password = "fixture-bud-password"
    hashed = subprocess.check_output([BUD, "hash-password"], input=password.encode()).decode().strip()
    bud_env = {**os.environ, "DESK_CONFIG": str(config),
               "DESK_PASSWORD_HASH": hashed, "BUD_AGENT_PASSWORD": SECRET,
               "BUD_FIXTURE_DISCOVERY_KEY": "private-fixture-key"}
    client = build_opener(HTTPCookieProcessor(http.cookiejar.CookieJar()))
    anonymous = build_opener()
    runtime = bud = None
    try:
        runtime = subprocess.Popen([OPENCODE, "serve", "--hostname", "127.0.0.1", "--port",
                                    str(runtime_port)], env=runtime_env, cwd=project)
        info = wait(lambda: call(client, runtime_url, "/api/info", basic=True))
        tag = (Path(__file__).resolve().parents[1] / "agent.lock").read_text().splitlines()[0]
        assert info["version"] == tag.removeprefix("v")
        try:
            call(anonymous, runtime_url, "/api/session")
            raise AssertionError("BUD Agent accepted anonymous access")
        except HTTPError as e:
            assert e.code == 401

        for flags in [[], ["--tui"], ["--web"], ["--web", "--tui"]]:
            bud = subprocess.Popen([BUD, "server", *flags], env=bud_env)
            capabilities = wait(lambda: call(client, bud_url, "/capabilities"))
            assert capabilities == {"web": "--web" in flags, "tui": "--tui" in flags}
            try:
                page = call(client, bud_url, "/")
                assert "--web" in flags and b"<title>BUD</title>" in page
            except HTTPError as e:
                assert "--web" not in flags and e.code == 404
            if flags != ["--web", "--tui"]:
                stop(bud)
                bud = None

        try:
            call(anonymous, bud_url, "/api/runs")
            raise AssertionError("BUD accepted anonymous access")
        except HTTPError as e:
            assert e.code == 401
        call(client, bud_url, "/api/login", {"email": "fixture@example.test", "password": password})
        from urllib.parse import urlencode
        skill_path = "/api/runtime/skills?" + urlencode({"project": str(project)})
        wait(lambda: {"opencode", "fixture-home"} <= {item["id"] for item in call(client, bud_url, skill_path)["skills"]})
        current_files = "/api/runtime/files?" + urlencode({"project": str(project), "prefix": "AGENTS"})
        assert any(item["path"] == str(project / "AGENTS.md") for item in call(client, bud_url, current_files)["files"])
        file_path = "/api/runtime/files?" + urlencode({"project": str(project), "prefix": str(other / "notes")})
        assert any(item["path"] == str(attached) for item in call(client, bud_url, file_path)["files"])
        for opener, url, expected in [
            (anonymous, file_path, 401),
            (client, "/api/runtime/files?" + urlencode({"project": str(project), "prefix": str(root / "outside")}), 400),
        ]:
            try:
                call(opener, bud_url, url)
                raise AssertionError("BUD allowed an unauthorized file search")
            except HTTPError as e:
                assert e.code == expected
        print("Discovered home skills and suggested an approved sibling file.")
        if os.environ.get("NODE_PATH"):
            subprocess.run(
                ["node", str(Path(__file__).with_name("browser-smoke.cjs")), "runtime-tags"],
                env={**os.environ, "BUD_FIXTURE_URL": bud_url, "BUD_FIXTURE_PROJECT": str(project),
                     "BUD_FIXTURE_ATTACHMENT": str(attached)},
                check=True,
            )
        assert call(client, bud_url, "/api/runtime/config", {"experimental": {"mcp_apps": False}})["updated"]
        record = call(client, bud_url, "/api/runs", {"agent_runtime_skills": ["opencode"], "provider": "fixture", "model": MODEL,
                      "prompt": f"Check the attached fixture $fixture-home @{json.dumps(str(attached))}", "project": str(project)})
        run = f"/api/runs/{record['id']}"
        wait(lambda: call(client, bud_url, run)["status"] == "waiting_approval")
        call(client, bud_url, run + "/decision", {"decision": "approve"})

        def completed():
            state = call(client, bud_url, run)
            if state["status"] == "failed":
                raise AssertionError(state)
            return state["status"] == "completed"

        def pending_read():
            completed()
            return call(client, bud_url, run + "/permissions")["data"]

        pending = wait(pending_read)
        assert pending[0]["action"] == "read", pending
        call(client, bud_url, run + "/permissions", {"permission": pending[0]["id"], "decision": "once"})
        wait(completed)
        sessions = call(client, runtime_url, "/api/session", basic=True)["data"]
        assert len(sessions) == 1, sessions
        session_id = sessions[0]["id"]
        history_path = f"/api/session/{session_id}/message"
        history = call(client, runtime_url, history_path, basic=True)["data"]
        assert any(skill["id"] == "opencode" for item in history if item.get("type") == "user" for skill in item.get("skills", []))
        assert any(part.get("text") == ANSWER for item in history for part in item.get("content", [])), history
        assert any(skill["id"] == "fixture-home" for item in history if item.get("type") == "user" for skill in item.get("skills", []))
        assert any(f["name"] == attached.name for item in history if item.get("type") == "user" for f in item.get("files", []))
        nested = project / "nested"
        nested.mkdir()
        for folder in (other, nested):
            (folder / "fixture.txt").write_text(SENTINEL + "\n")

        def start(path):
            record = call(client, bud_url, "/api/runs", {"provider": "fixture", "model": MODEL,
                          "prompt": "Read the fixture in this project.", "project": str(path)})
            return f"/api/runs/{record['id']}"

        first, second = start(project), start(other)
        for item in (first, second):
            wait(lambda: call(client, bud_url, item)["status"] == "waiting_approval")
            call(client, bud_url, item + "/decision", {"decision": "approve"})
        for item in (first, second):
            wait(lambda: call(client, bud_url, item + "/permissions")["data"])
        assert all(call(client, bud_url, item)["status"] == "working" for item in (first, second))
        overlapping = start(nested)
        time.sleep(1)
        assert call(client, bud_url, overlapping)["status"] == "queued"
        call(client, bud_url, first + "/decision", {"decision": "cancel"})
        wait(lambda: call(client, bud_url, overlapping)["status"] == "waiting_approval")
        permission = call(client, bud_url, second + "/permissions")["data"][0]
        call(client, bud_url, second + "/permissions", {"permission": permission["id"], "decision": "once"})
        wait(lambda: call(client, bud_url, second)["status"] == "completed")
        call(client, bud_url, overlapping + "/decision", {"decision": "decline"})
        print("Separate projects ran concurrently; a nested project waited for cancellation.")
        discovery = call(client, bud_url, "/api/runs", {
            "provider": "fixture-discovery", "model": MODEL,
            "prompt": "Exercise provider discovery.", "project": str(project),
        })
        discovered_run = f"/api/runs/{discovery['id']}"
        wait(lambda: call(client, bud_url, discovered_run)["status"] == "waiting_approval")
        call(client, bud_url, discovered_run + "/decision", {"decision": "approve"})

        def discovered():
            state = call(client, bud_url, discovered_run)
            if state["status"] == "failed":
                raise AssertionError(state)
            return state["status"] == "completed"

        wait(discovered)
        assert str(project) in call(client, bud_url, "/api/workspaces/recent")["workspaces"]
        assert "private-fixture-key" not in json.dumps(call(client, runtime_url, "/api/config", basic=True))
        try:
            call(anonymous, bud_url, "/api/runtime/provider/fixture-discovery/chat/completions",
                 {"model": MODEL, "messages": []})
            raise AssertionError("Model bridge accepted an anonymous request")
        except HTTPError as error:
            assert error.code == 401
        print("Discovered a model configured only in BUD and forwarded its credential privately.")
        bad_model = call(client, bud_url, "/api/runs", {
            "provider": "fixture", "model": "missing-fixture-model",
            "prompt": "Exercise the configured model fallback.", "project": str(project),
        })
        fallback_run = f"/api/runs/{bad_model['id']}"
        wait(lambda: call(client, bud_url, fallback_run)["status"] == "waiting_approval")
        call(client, bud_url, fallback_run + "/decision", {"decision": "approve"})

        def fallback_completed():
            status = call(client, bud_url, fallback_run)["status"]
            assert status != "failed", "The default model fallback failed"
            return status == "completed"

        wait(fallback_completed)
        fallback_events = []
        with client.open(bud_url + fallback_run + "/events", timeout=5) as stream:
            for line in stream:
                if line.startswith(b"data:"):
                    event = json.loads(line[5:])
                    fallback_events.append(event["body"])
                    if event["kind"] == "answer":
                        assert "Completed using the default fixture model." in event["body"], event
                        break
            else:
                raise AssertionError("The fallback reply did not reach the dashboard")
        assert sum("Retrying with BUD Agent" in event for event in fallback_events) == 1, fallback_events
        print("A missing model fell back to the configured runtime default within the same BUD run.")
        sample = subprocess.check_output(["ps", "-o", "rss=", "-p", f"{bud.pid},{runtime.pid}"], text=True)
        print("Combined BUD and BUD Agent fixture RSS in KiB:", sum(map(int, sample.split())))

        stop(bud)
        bud = None
        assert call(client, runtime_url, history_path, basic=True)["data"] == history
        stop(runtime)
        runtime = subprocess.Popen([OPENCODE, "serve", "--hostname", "127.0.0.1", "--port",
                                    str(runtime_port)], env=runtime_env, cwd=project)
        assert wait(lambda: call(client, runtime_url, history_path, basic=True))["data"] == history
        print("The real BUD Agent read tool returned fixture content to the next model turn.")
        print("BUD Agent is the authoritative session store across client and runtime restart.")
    finally:
        stop(bud)
        stop(runtime)
        model.shutdown()
