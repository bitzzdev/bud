"""Loopback UI for an OpenSSH port forward from a laptop or Termux."""
import html
import http.client
import ipaddress
import json
import os
import re
import subprocess
import sys
import threading
from collections import deque
from pathlib import Path
from tempfile import NamedTemporaryFile
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs

HOST = "127.0.0.1:3211"
CONNECTOR_HOSTS = {HOST, "localhost:3211"}
DASHBOARD_HOST = "127.0.0.1"
DASHBOARD_PORT = 3210
DASHBOARD = f"http://{DASHBOARD_HOST}:{DASHBOARD_PORT}/"
DESTINATION = Path(__file__).with_name("destination")
process = None
ssh_errors = deque(maxlen=8)
current = {"host": "", "user": "", "port": "22", "key": ""}


def parse_destination(value):
    user, separator, host = value.strip().partition("@")
    if not separator or not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}", user):
        raise ValueError("Enter a destination like dev@192.0.2.10.")
    if host.startswith("[") and host.endswith("]"):
        host = host[1:-1]
    if ":" in host:
        if "%" in host:
            raise ValueError("Enter an IPv6 address without an interface suffix.")
        try:
            ipaddress.IPv6Address(host)
        except ValueError:
            raise ValueError("Enter a valid IPv6 address.") from None
    elif not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.-]{0,252}", host):
        raise ValueError("Enter a valid IP address or hostname.")
    return user, host


def save_destination():
    file = NamedTemporaryFile(mode="w", encoding="utf-8", dir=DESTINATION.parent, delete=False)
    temporary = Path(file.name)
    try:
        with file:
            json.dump(current, file)
        os.replace(temporary, DESTINATION)
    finally:
        temporary.unlink(missing_ok=True)


def prepare_destination():
    try:
        saved = DESTINATION.read_text(encoding="utf-8")
        if saved.lstrip().startswith("{"):
            current.update(validated(json.loads(saved)))
        else:
            current["user"], current["host"] = parse_destination(saved)
        return
    except FileNotFoundError:
        pass
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        print("Could not load the saved SSH destination.", file=sys.stderr)

    if not sys.stdin.isatty() or probe_dashboard()[0] != "closed":
        return
    while True:
        try:
            value = input("VPS SSH destination (user@ip, Enter to skip): ")
        except EOFError:
            return
        if not value.strip():
            return
        try:
            user, host = parse_destination(value)
        except ValueError as error:
            print(error, file=sys.stderr)
            continue
        current.update(user=user, host=host)
        try:
            save_destination()
        except OSError:
            print("Could not save the SSH destination. Using it for this session.", file=sys.stderr)
        return


def collect_errors(stream, errors):
    with stream:
        for line in iter(lambda: stream.readline(1024), b""):
            errors.append(line.decode("utf-8", errors="replace").strip())


def validated(proposal):
    user, host = parse_destination(f"{proposal['user']}@{proposal['host']}")
    port, key = proposal["port"], proposal["key"]
    if not re.fullmatch(r"[0-9]{1,5}", port) or not 1 <= int(port) <= 65535 or "\0" in key:
        raise ValueError("Enter a valid SSH port and private key path.")
    return {"host": host, "user": user, "port": port, "key": key}


def probe_dashboard():
    state, detail = probe_origin(DASHBOARD_HOST)
    if state == "occupied" and detail == 403:
        return probe_origin("localhost")
    return state, detail


def probe_origin(host):
    connection = http.client.HTTPConnection(DASHBOARD_HOST, DASHBOARD_PORT, timeout=0.5)
    try:
        try:
            connection.connect()
        except ConnectionRefusedError:
            return "closed", None
        except OSError:
            return "occupied", None
        try:
            headers = {"Host": f"{host}:{DASHBOARD_PORT}"}
            connection.request("GET", "/capabilities", headers=headers)
            response = connection.getresponse()
            if response.status == 200:
                payload = response.read(1024)
                try:
                    capabilities = json.loads(payload)
                except ValueError:
                    capabilities = None
                if (isinstance(capabilities, dict) and capabilities.get("web") is True
                        and isinstance(capabilities.get("tui"), bool)):
                    return "ready", f"http://{host}:{DASHBOARD_PORT}/"
            elif response.status not in {404, 405}:
                return "occupied", response.status
            response.close()
            connection.close()
            connection.request("GET", "/", headers=headers)
            response = connection.getresponse()
            if response.status == 200 and b"<title>BUD</title>" in response.read(4096):
                return "ready", f"http://{host}:{DASHBOARD_PORT}/"
            return "occupied", response.status
        except (OSError, http.client.HTTPException):
            return "occupied", None
    finally:
        connection.close()


def connect(proposal):
    global process, ssh_errors
    owned = process is not None and process.poll() is None
    if owned and proposal == current:
        return
    if owned:
        # A destination change replaces only the tunnel this connector launched.
        stop()
    state, _ = probe_dashboard()
    if state != "closed":
        current.update(proposal)
        ssh_errors.clear()
        return
    ssh_errors = deque(maxlen=8)
    args = ["ssh", "-F", "/dev/null", "-N", "-T", "-o", "BatchMode=yes", "-o", "ForwardAgent=no",
            "-o", "ExitOnForwardFailure=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=8",
            "-p", proposal["port"], "-l", proposal["user"], "-L", "127.0.0.1:3210:127.0.0.1:3210"]
    if proposal["key"]:
        args += ["-i", proposal["key"]]
    process = subprocess.Popen([*args, "--", proposal["host"]], stdin=subprocess.DEVNULL, stderr=subprocess.PIPE)
    threading.Thread(target=collect_errors, args=(process.stderr, ssh_errors), daemon=True).start()
    current.update(proposal)


def dashboard_status(dashboard=None):
    state, response = dashboard if dashboard is not None else probe_dashboard()
    owned = process is not None and process.poll() is None
    if state == "ready":
        if owned:
            return "ready", "BUD is reachable through SSH. Opening the dashboard…"
        return "ready", "Reusing the BUD dashboard on local port 3210. Opening it now…"
    if state == "occupied":
        if response == 403 and owned:
            return "dashboard", "BUD rejected the request. Check its configured web origin on the VPS."
        if owned:
            return "dashboard", "SSH tunnel is open. Waiting for BUD to answer on VPS port 3210…"
        return "dashboard", "Local port 3210 is in use. Waiting for it to answer as BUD…"
    if process is None:
        return "disconnected", "Disconnected."
    status = process.poll()
    if status is None:
        return "ssh", f"Opening the SSH tunnel to {current['user']}@{current['host']}…"
    details = "\n".join(ssh_errors.copy()).lower()
    if "permission denied" in details:
        return "failed", "SSH authentication failed. Select your private key file or load it into ssh-agent."
    if "host key verification failed" in details or "host identification has changed" in details:
        return "failed", "SSH host verification failed. Verify the VPS host key before reconnecting."
    return "failed", f"SSH exited with status {status}. Check the SSH details and reconnect."


CONNECT_SCRIPT = """
const statusLine = document.getElementById("connection-status");
const spinner = document.getElementById("spinner");
const diagnostics = document.getElementById("ssh-details");
const target = document.getElementById("dashboard");
const deadline = Date.now() + 25000;
async function poll() {
  try {
    const response = await fetch("/status", {cache: "no-store"});
    if (!response.ok) throw new Error();
    const status = await response.json();
    if (status.dashboard) target.href = status.dashboard;
    statusLine.textContent = status.message;
    spinner.hidden = !["ssh", "dashboard", "ready"].includes(status.stage);
    diagnostics.hidden = !status.details || status.stage === "ready";
    diagnostics.querySelector("pre").textContent = status.details;
    target.hidden = status.stage !== "ready";
    if (status.stage === "ready") {
      location.replace(target.href);
      return;
    }
    if (spinner.hidden) return;
  } catch {
    statusLine.textContent = "Waiting for the local BUD connector to respond…";
  }
  if (Date.now() >= deadline) {
    spinner.hidden = true;
    statusLine.textContent += " Use Check connection to try again.";
    return;
  }
  setTimeout(poll, 800);
}
if (!spinner.hidden) poll();
"""


class ConnectionUI(BaseHTTPRequestHandler):
    def handle(self):
        try:
            super().handle()
        except ConnectionError:
            # A browser can navigate away while SSH is still starting.
            self.close_connection = True

    def answer(self, status, message="", *, redirect=True):
        choices = "".join(
            f'<label>{label}<input name="{name}" value="{html.escape(current[name], quote=True)}"></label>'
            for name, label in [("host", "VPS address"), ("user", "SSH user"),
                                ("port", "SSH port"), ("key", "Private key path (optional)")]
        )
        dashboard = probe_dashboard()
        stage, connection_status = dashboard_status(dashboard)
        destination = dashboard[1] if stage == "ready" else DASHBOARD
        diagnostics = html.escape("\n".join(ssh_errors.copy()))
        spinner_hidden = "" if redirect and stage in {"ssh", "dashboard", "ready"} else "hidden"
        details_hidden = "hidden" if not diagnostics or stage == "ready" else ""
        target_hidden = "hidden" if stage != "ready" else ""
        page = f"""<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width"><title>BUD Connection</title>
<script defer src="/connect.js"></script>
<style>
:root{{color-scheme:dark}}
body{{background:#151515;color:#eee;font:15px system-ui;margin:6vh auto;padding:0 18px;max-width:470px}}
form{{border:1px solid #555;padding:20px}}label{{display:block;margin:12px 0}}
input{{display:block;width:100%;box-sizing:border-box}}input,button{{background:#252525;color:#eee;border:1px solid #777;padding:8px;font:inherit}}
a{{color:#fff;margin-right:12px}}pre{{white-space:pre-wrap;overflow-wrap:anywhere}}
[hidden]{{display:none!important}}
.status{{display:flex;align-items:center;gap:10px;margin:16px 0}}
#spinner{{flex:none;width:13px;height:13px;border:2px solid #505050;border-top-color:#fff;border-radius:50%;animation:spin .8s linear infinite}}
@keyframes spin{{to{{transform:rotate(360deg)}}}}
@media(prefers-reduced-motion:reduce){{#spinner{{animation:none}}}}
</style>
<h1>BUD</h1><p>Connect to your VPS over SSH.</p>
<form method="post" action="/">{choices}<button name="action" value="connect">Connect</button>
<button name="action" value="disconnect">Disconnect</button></form>
<div class="status" role="status"><span id="spinner" aria-hidden="true" {spinner_hidden}></span>
<span id="connection-status">{html.escape(message or connection_status)}</span></div>
<a id="dashboard" href="{destination}" {target_hidden}>Open BUD</a><a href="/">Check connection</a>
<details id="ssh-details" {details_hidden}><summary>SSH details</summary><pre>{diagnostics}</pre></details>
</html>"""
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(page.encode())

    def do_GET(self):
        if self.headers.get("Host") not in CONNECTOR_HOSTS:
            return self.send_error(403)
        if self.path == "/":
            state, destination = probe_dashboard()
            if state == "ready":
                self.send_response(303)
                self.send_header("Location", destination)
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                return
            return self.answer(200)
        if self.path == "/settings":
            return self.answer(200, redirect=False)
        if self.path == "/connect.js":
            body, content_type = CONNECT_SCRIPT, "text/javascript; charset=utf-8"
        elif self.path == "/status":
            dashboard = probe_dashboard()
            stage, message = dashboard_status(dashboard)
            body = json.dumps({"stage": stage, "message": message, "details": "\n".join(ssh_errors.copy()),
                               "dashboard": dashboard[1] if stage == "ready" else None})
            content_type = "application/json; charset=utf-8"
        else:
            return self.send_error(404)
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body.encode())


    def do_POST(self):
        host = self.headers.get("Host")
        if host not in CONNECTOR_HOSTS or self.headers.get("Origin") != "http://" + host or self.path != "/":
            return self.send_error(403)
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= 8192:
                raise ValueError()
            values = parse_qs(self.rfile.read(length).decode(), keep_blank_values=True, max_num_fields=8)
            action = values["action"][0]
            if action == "disconnect":
                stop()
                ssh_errors.clear()
                return self.answer(200, "Released the managed SSH connection. Runs continue on the VPS.", redirect=False)
            if action != "connect":
                raise ValueError()
            proposal = validated({name: values[name][0].strip() for name in current})
            connect(proposal)
        except ConnectionError:
            raise
        except ValueError as error:
            return self.answer(400, str(error) or "Check the VPS address, SSH user and port.", redirect=False)
        except (KeyError, OSError):
            return self.answer(400, "Check the connection settings and local OpenSSH setup.", redirect=False)
        try:
            save_destination()
        except OSError:
            print("Could not save the SSH destination. Using it for this session.", file=sys.stderr)
        self.send_response(303)
        self.send_header("Location", "/")
        self.end_headers()


def stop():
    global process
    if process is not None:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        process = None


if __name__ == "__main__":
    prepare_destination()
    try:
        with HTTPServer(("127.0.0.1", 3211), ConnectionUI) as server:
            if current["host"]:
                try:
                    connect(current.copy())
                except (ValueError, OSError) as error:
                    print(f"Automatic SSH connection could not start: {error}", file=sys.stderr)
            print(f"BUD connection settings at http://{HOST}", flush=True)
            server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        stop()
