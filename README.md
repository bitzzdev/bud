# BUD

A Rust web API and background commander for running model-assisted work on a VPS. Sign in from a phone or desktop, choose a model, and submit a prompt. The browser can disconnect after submission. PostgreSQL persists the run and the worker keeps executing on the server.

## License

BUD’s original code and documentation are licensed under [DPCL-1.0](LICENSE). Commercial use requires a separate written license from Dev Borah. Third-party components retain their own licenses. See [contributions and attribution](CONTRIBUTIONS.md).

Originally developed by Dev Borah (bitz.dev). [Official website](https://bitz.is-a.dev/)

## Run lifecycle

The API queues each run and returns its ID. With the native worker enabled, BUD waits for approval and then uses its own tools to inspect, edit, and test the selected project. Runs without a project use a fresh workspace. With the native worker disabled, BUD responds in chat. Previously approved legacy tasks still use their stored worker.

The dashboard shows BUD’s visible progress, tool calls, and captured check output as events saved on the VPS. **Interrupt & send** adds your message to the current run. BUD switches to the follow-up after any in-flight tool reaches a saved checkpoint. You can also follow up after the result. Runs remain available on other signed-in devices. The dashboard streams visible model text as it arrives. Independent project reads run in parallel. BUD keeps file edits in order and can start multiple registered checks. It can inspect live output, send input, or signal checks it starts.

Start a new chat for each VPS project. By default, BUD can run four chats at once. Runs in the same project or in nested project directories wait for each other. Switch between active runs in **Project runs** to follow, interrupt, or stop each one independently. Set `max_main_agents` in `desk.toml` to change the limit, then restart the worker.

Open the **⋯** menu in **Project runs** to rename a session or delete it after the run has stopped.

Use the sub-agent icon in the composer to assign a parallel reviewer or collaborator. Add as many assignments as needed. They run in groups of up to eight, share work and replies with BUD, and can propose changes while BUD applies and verifies edits in the approved project.

Use **Browse VPS** in **Project & attachments** to find a workspace. The model picker offers reasoning controls for supported provider formats. Configure OpenRouter, NVIDIA NIM, or additional OpenAI-compatible providers in **Settings**.

In **Settings → Project access**, an owner can enable automatic approval for new runs with a selected project. BUD still limits file access to that project and uses the existing registered development checks. Fresh workspaces and attached release binaries continue to ask for approval.

## BUD Agent

The VPS setup installs BUD Agent on Linux x86_64 and ARM64. See the [runtime and deployment guide](docs/agent-runtime.md) and [contributions and attribution](CONTRIBUTIONS.md).

## Local setup

Install a current stable Rust toolchain, PostgreSQL 17 or Docker with Compose, and optionally the Codex CLI.

1. Run `cargo build --locked --release`.
2. Set up a local database or use the included Compose file. Create an owner-readable `deploy/.env` with a random `POSTGRES_PASSWORD` and run `docker compose --env-file deploy/.env -f deploy/compose.yaml up -d`.
3. Copy `desk.example.toml` to `desk.toml`. Set your email and an absolute, writable workspace path.
4. In Bash, run the following to generate a password hash without echoing the password.

   ```bash
   read -r -s -p 'Desk password: ' desk_password
   printf '\n'
   printf '%s' "$desk_password" | target/release/bud hash-password
   unset desk_password
   ```

5. Export `DESK_PASSWORD_HASH` with that Argon2id hash and `DATABASE_URL` with your loopback connection string. Export provider API keys such as `KILO_API_KEY` or `OPENAI_API_KEY` on the server. Keep those values outside Git.

   ```sh
   target/release/bud web
   # In another terminal with DATABASE_URL and the provider keys set:
   target/release/bud worker
   ```

6. Open `http://127.0.0.1:3210` and sign in. Kilo model discovery can work without a key. Inference depends on the provider's account, model, and rate limits. Select a model with tool calling to use the native worker.

## Deploy to a Linux VPS

1. Point a DNS name at the VPS and install Caddy, Docker with Compose, and the compiled binary at `/usr/local/bin/bud`.
2. Start PostgreSQL with the Compose file using a private deployment directory and a strong database password. PostgreSQL and the Rust API are bound to loopback. Keep database connections on the VPS, as the sample connection uses a local plaintext transport. Expose HTTPS through Caddy, and preserve its automatic certificate management.
3. Create dedicated, unprivileged system users `vps-agent-web` and `vps-agent-worker`. Install the example config as `/etc/vps-agent-desk/desk.toml`. Set `origin` to your exact HTTPS origin, with no trailing slash. Leave the loopback `bind` unchanged unless the proxy upstream is updated too.
4. Create root-readable `/etc/vps-agent-desk/web.env` with `DATABASE_URL`, `DESK_PASSWORD_HASH` and the provider keys for catalog access. Create root-readable `worker.env` in the same directory with `DATABASE_URL` and the keys used for commander and text-worker inference. Quote the hash so that its dollar signs are preserved. For example, set `DESK_PASSWORD_HASH='$argon2id$…'`. The worker does not need the owner password hash.
5. Install the two service unit files into `/etc/systemd/system/`. Run `systemctl daemon-reload` and `systemctl enable --now vps-agent-web vps-agent-worker`. Install the Caddy configuration with your DNS name and reload Caddy. Review logs with `journalctl -u vps-agent-web -u vps-agent-worker`.
6. Sign in over HTTPS. Submit a run, disconnect, then sign in from another device to reopen it. Back up the PostgreSQL volume and any workspaces you want to retain.

### Worker setup

Enable `[openai_worker]` only when the provider and model in that block are available for inference. The text worker receives the delegated prompt through a provider client. The commander sends worker summaries back to the selected commander provider.

Enable `[codex]` after installing Bubblewrap, a standalone Codex CLI binary that supports the configured flags, and authenticating it under the dedicated worker account. Keep its login and home separate from your own. Create the configured Codex home and use a Linux host that allows unprivileged Bubblewrap namespaces. Set `binary` to the actual Codex executable, since package manager wrapper scripts may rely on files outside the sandbox mounts. The app clears the child environment and starts Bubblewrap with a dedicated process namespace and a filesystem containing a fresh workspace, the Codex home, runtime files and certificate/DNS configuration. The CLI can reach its provider. Its own workspace-write sandbox disables network access for model shell commands. The process does not receive the web password hash or provider API keys via the command line or inherited environment. Each approval is tied to one stored task. Use the same worker account only for this application's work, with no sudo or unrelated credentials, and inspect the workspace before moving results into another project. The dedicated Codex home contains the CLI’s own authentication. Keep it out of the workspaces and verify the installed CLI’s sandbox behavior before enabling the adapter. Run work from untrusted users on separately isolated infrastructure.

The app is a single-owner service. It uses an Argon2id password hash, persistent sign-in throttling, server-side sessions, and secure cookies under HTTPS. Keep provider configuration server-side. Worker prompts, transcripts and workspaces may contain private project data. Treat database and workspace backups accordingly.


## Use BUD from localhost on a laptop or Android

Run the BUD API and worker on the VPS with the sample loopback origin and bind. Run `./setup-client.sh` on your laptop or in Termux, then open `http://127.0.0.1:3211`. On first launch, enter `user@ip`. First verify the VPS host key with OpenSSH and load an encrypted key into ssh-agent if applicable. The connector saves the SSH destination, port, and optional local key path. It reconnects on startup, shows whether SSH or the VPS web server is still starting, and opens `http://127.0.0.1:3210` as soon as BUD responds. Use `http://127.0.0.1:3211/settings` to change the destination while connected. Disconnecting leaves VPS jobs running.

## Configure providers, models, and VPS projects

Generate a 32-byte key with `openssl rand -hex 32` and set the same `BUD_SETTINGS_KEY` in the web and worker environments before storing API keys. Keep this key with your private deployment configuration and back it up separately from PostgreSQL. In BUD's **Settings**, configure API endpoints, enter or clear provider keys, and save commander and text-worker models. Saved API keys are encrypted in PostgreSQL and the settings response exposes only their presence. Existing environment keys remain available until overridden or cleared. Listener, owner authentication, database connection, optional base directory for relative project paths and executable paths remain VPS operator settings.

Enter an absolute VPS project path such as `/home/dev/ATY` in the run form. BUD shows the resolved path for approval. If you set `project_root`, relative paths such as `ATY` are resolved inside it. The BUD service account needs access to the project folder. BUD edits the approved project in place and runs registered development checks with Bubblewrap. An attached GitHub Release binary is verified against its SHA-256 and exposed read-only at `/artifact` during checks. Installing a system-wide binary remains an operator action.

## Setup scripts

To install the verified staging build on Linux x86-64 or ARM64, install
Git, GitHub CLI, and the VPS dependencies below. Run `gh auth login` once,
then run the installer as the user who will run BUD.

```bash
git clone --branch pre-prod https://github.com/bitzzzdev/bud.git
cd bud
bash setup-vps.sh
```

The installer downloads both checked binaries from successful GitHub Actions
runs for the checkout's exact commit. It verifies their SHA-256 checksums,
then starts BUD. To update, run `git pull --ff-only` and rerun the installer.
Use `bash setup-vps.sh --staging` to opt in from another branch at a tested
commit. Set `BUD_VERSION` to install a tagged release instead.

From a BUD checkout or extracted source archive, run `./setup-vps.sh` on the
Linux VPS or local Linux machine as the user who will run BUD. Install PostgreSQL
server tools, tmux, OpenSSL, curl, Python 3, and the standard Linux tar and
checksum tools first. Install Bubblewrap for the built-in coding worker.
The script downloads the matching GitHub Release binary and verifies its
SHA-256 before installing. For a private repository, sign in with `gh auth login`
on the VPS. If a compatible asset is unavailable, the installer exits. Set
`BUD_BUILD_FROM_SOURCE=1` to allow a source build with stable Rust and Cargo.
Set `BUD_VERSION=v0.4.1` to pin a tag and `BUD_HOME` to select the private
installation directory. The first run prompts for your email and password.
It preserves configuration and generated encryption credentials on reruns.
The web and worker processes run under tmux. PostgreSQL stores its database under the private installation directory. Use the systemd deployment above for startup after reboot.

Run `./setup-client.sh` on the laptop or in Termux. It installs the Python
SSH connector for your user and starts its connection page at
`http://127.0.0.1:3211`. Use `--install-only` to skip starting the page.
The client requires Python 3 and OpenSSH. Set `BUD_REF` to pin the remote script
ref when running the installer outside a checkout. Verify the VPS host key
in OpenSSH before connecting.

## Built-in BUD coding agent

Docker is optional. New runs of `setup-vps.sh` start an ordinary PostgreSQL
server as your unprivileged user via a private Unix socket. Install
PostgreSQL server tools, tmux, Python 3, curl, OpenSSL, and Bubblewrap using
your distribution packages. Use `BUD_PG_BIN` if PostgreSQL's executables
are outside the system path. Set `BUD_DATABASE_URL` on the first install
to use an existing PostgreSQL database instead. Existing Docker-backed
installations retain their database until you explicitly migrate it.
The installer uses a compatible release. To build the current checkout when a
compatible release is unavailable, opt in with `BUD_BUILD_FROM_SOURCE=1`.

For local coding, run BUD on your Linux laptop and visit
`http://127.0.0.1:3210`. On a VPS, use the same interface over the client
SSH tunnel. From either device, you can also run:

```bash
python3 tools/bud-task.py --email you@example.com --provider kilo \
  --model YOUR_TOOL_CAPABLE_MODEL --project my-project \
  "Fix the failing parser test and explain the change"
```

Enable `[native]` in `desk.toml` and enter the project path. The installer enables it on a new configuration when
Bubblewrap is available. Existing installs can add the block from
`desk.example.toml` and restart. With a project selected, BUD asks you to
approve the task, then uses the selected model directly to browse, read,
create and edit regular text files, run checks, and report progress.
It writes into that project's working tree. Use a Git branch or worktree
when you want a separate set of edits.

The command tool executes exact registered checks without a shell, in a
network-isolated Bubblewrap process with the project mounted read-only. Check
outputs can go under its temporary directory. Use `[native.checks]` to register an
installed build or test tool such as Fizz with fixed arguments. Keep
credentials and deployment configuration outside the project tree.
A rejected command never runs. BUD receives the reason as a tool result
and can revise its next action. BUD can work on its source in an approved
project through the same process. Deploying those changes is a separate
operator action.

### Command safety reviewer

Built-in BUD project commands always pass the registered-command check, the
18 seeded command rules, and the saved deny list. Rules cover destructive file
and disk operations, privileged shells, system configuration, network tools,
and related host administration. The checks apply to the requested command
and the resolved registered arguments. Blocking a command sends the reason to
BUD as a tool result and records it in the run timeline.

The **Command safety** banner shows whether the optional background reviewer
is on. It starts off. Enable it to ask the selected model to review proposed
commands that match neither a built-in rule nor a saved block. It receives the
command and resolved arguments, so command text should exclude credentials.
A denial is stored in PostgreSQL using a command fingerprint and risk category,
and still applies after turning the reviewer off. Review failures block
execution while the reviewer is on. A successful review does not expand the
registered commands or sandbox permissions. This feature covers the built-in
BUD coding agent. The optional Codex adapter uses its own sandbox and approval.

### Installer startup errors

The installer waits for the web listener and the database worker independently.
If a process exits, check `web.log` or `worker.log` under your BUD installation
directory (by default `~/.local/share/bud`). PostgreSQL startup messages are in
`postgres.log`. The installer uses that directory's `desk.toml` and
`runtime.env`. Keep `runtime.env` private and preserve it when retrying.

### Skills, rooms, and sub-agents

Use **Skills & rooms** to add several public GitHub repositories, upload
Markdown, text, ZIP or tar archives, and write skills. Source archives are
read as data. BUD imports eligible text files without extracting files onto
the VPS or running repository code. Uploads are limited to 1 MiB and each
source to 50 instruction files of up to 4,000 bytes. Repository imports read
`SKILL.md` files from the default branch and check for new commits about
every 15 minutes while the skill checker is enabled. Failed updates keep
the last working revision.

Use a room name on a skill or source, then enter the same name on a run to
scope those instructions to that room. Blank rooms are available to every run.
The VPS database stores skills, source settings, sub-agents, and run progress.
Signing in from another device shows the same data. Keep backing up PostgreSQL
and the project files to protect against VPS loss.

The **Sub-agents** panel lets you configure the built-in skill and danger
checkers without editing their system instructions. Custom advisers have a
name, prompt, and activation mode. Always-active advisers contribute
periodically during coding runs, on-request advisers respond when BUD calls
them, and disabled advisers are skipped. Advisers reuse the run model and
provide text guidance within BUD's existing permissions.

Native coding runs continue across checkpoints until BUD finishes with
verification, needs help, or is cancelled. BUD pauses on repeated lack of
progress or model failures. After a restart, safe checkpoints resume and an
in-flight tool action pauses for owner review. Use **Resume** to continue
a paused run. You can include a note for BUD before resuming. Edits require a successful registered development check
after the last change before BUD can declare completion.

The dashboard layout is adapted from the
[Apache-2.0 Eve Chat template](https://github.com/vercel/eve/tree/main/apps/templates/eve-chat-template).
BUD serves the adapted UI from its Rust process.

### Browser terminal

To enable web terminals, put `terminal_shell = "/bin/bash"` near the top of
`desk.toml`, before the first section, and restart BUD. Connect through your SSH
tunnel or configured HTTPS origin, sign in, and open **Terminal → New tab**.
Each tab has its own interactive shell and uses the Linux account running
the web service. BUD refuses to start terminal sessions as root. The browser
terminal is owner-operated and has no connection to the coding agent's tools.

**Hide** keeps the tabs open in the current browser page. Closing a tab,
disconnecting, or signing out ends its session. Tabs idle for 30 minutes close.
Run a long job in tmux if it needs to outlive the browser. BUD caps the number
of simultaneous terminals at eight.

### Release architectures

The GitHub Actions release workflow packages Linux GNU executables for
x86-64, i686, ARM64, ARMv7 hard-float, ARMv5TE soft-float, PowerPC,
PowerPC64, PowerPC64 little-endian, RISC-V 64, s390x, and SPARC64.
GitHub builds x86-64 and ARM64 natively and smoke-tests cross builds with
QEMU. Every asset has a SHA-256 checksum. Version tags publish the artifacts.
Dev pushes and manual runs build and test the matrix. The VPS installer picks
the matching ABI when a release asset is available.

The local connector at port 3211 reuses a verified BUD dashboard or existing tunnel on port 3210. It starts SSH when the local port is free.


## Codex CLI, Gmail, and Slack

1. Install and sign in to the native Codex CLI under the BUD service account. Enable the sample `[codex]` configuration in `desk.toml`, using an isolated `codex_home` and the absolute path to the executable. Select **Codex CLI** and a project in the dashboard.
2. Optionally set `[verify]` with an absolute executable and arguments, such as `command = ["/usr/bin/cargo", "test", "--offline"]`. BUD makes the approved workspace writable, runs the prompt through Codex, then runs this fixed check without network access. BUD records the result in Run activity.
3. For unread Gmail alerts, put `BUD_GMAIL_CLIENT_ID`, `BUD_GMAIL_CLIENT_SECRET`, and `BUD_GMAIL_REFRESH_TOKEN` in the private worker environment. Use an offline OAuth grant with scope `https://www.googleapis.com/auth/gmail.metadata`. The background worker checks the inbox once a minute and stores message IDs for deduplication. It never downloads message bodies or forwards them to Codex. To disconnect, remove those variables, restart BUD, and revoke the grant in Google Account settings.
4. For Slack alerts, set `BUD_SLACK_WEBHOOK_URL` to the Slack app’s incoming webhook for the channel you chose. Slack receives generic notices for unread Gmail, approval requests, and Codex results. Details stay in the authenticated BUD dashboard. The BUD worker retries queued Slack delivery after a connection failure.

Use the included `vps-agent-worker` systemd service to keep work running across logouts and reboots. Store the integration values in `/etc/vps-agent-desk/worker.env` and restart that service. Under the hardened service unit, put the Codex home under `/var/lib/vps-agent-worker`. For projects elsewhere, grant the service write access to each approved project with a `ReadWritePaths=` drop-in and ensure the service user owns or can write the project. The existing VPS installer can install a matching BUD release.
