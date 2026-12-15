use crate::{App, config::Codex, db, worker::Run};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

struct ProcessGroup(Option<u32>);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0 {
            use nix::{
                sys::signal::{Signal, killpg},
                unistd::Pid,
            };
            let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
        }
    }
}

fn sandbox(config: &Codex, project: &Path) -> Command {
    let mut command = Command::new(&config.bubblewrap);
    command.args([
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-ipc",
        "--die-with-parent",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/home/worker",
    ]);
    for path in [
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/etc/ssl",
        "/etc/resolv.conf",
        "/etc/hosts",
        "/etc/nsswitch.conf",
        "/etc/passwd",
        "/etc/group",
        "/etc/ld.so.cache",
    ] {
        command.args(["--ro-bind-try", path, path]);
    }
    command
        .arg("--bind")
        .arg(project)
        .arg("/workspace")
        .current_dir(project)
        .env_clear()
        .env("HOME", "/home/worker")
        .env("PATH", &config.path)
        .env("LANG", "C.UTF-8")
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command
}

pub async fn run(app: &App, run: &Run, instruction: &str) -> Result<String, String> {
    let config = app
        .config
        .codex
        .as_ref()
        .ok_or("Configure the Codex CLI first")?;
    let project = app
        .config
        .approved_project(&run.project)?
        .ok_or("Choose a project for the Codex CLI run")?;
    if run.artifact.is_some() {
        return Err("Codex CLI project runs cannot attach release artifacts".into());
    }
    let mut command = sandbox(config, &project);
    command
        .arg("--ro-bind")
        .arg(&config.binary)
        .arg("/codex-exec")
        .arg("--bind")
        .arg(&config.codex_home)
        .arg("/codex-home")
        .args(["--chdir", "/workspace", "--"]);
    if config.desktop {
        command.args([
            "/usr/bin/xvfb-run",
            "-a",
            "--server-args=-screen 0 1440x900x24 -nolisten tcp",
        ]);
    }
    command
        .args([
            "/codex-exec",
            "-a",
            "never",
            "exec",
            "--sandbox",
            "workspace-write",
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "-c",
            "sandbox_workspace_write.network_access=false",
            "-c",
            "shell_environment_policy.inherit=none",
            "-",
        ])
        .env("CODEX_HOME", "/codex-home")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    write_event(
        app,
        &run.id,
        "worker",
        "Codex CLI started in the approved workspace.",
    )
    .await?;
    let mut child = command
        .spawn()
        .map_err(|_| "Could not start isolated Codex CLI")?;
    let mut group = ProcessGroup(child.id());
    let mut stdin = child.stdin.take().ok_or("Codex stdin is unavailable")?;
    let stdout = child.stdout.take().ok_or("Codex stdout is unavailable")?;
    let answer = timeout(Duration::from_secs(900), async {
        stdin
            .write_all(instruction.as_bytes())
            .await
            .map_err(|_| "Could not send prompt to Codex")?;
        drop(stdin);
        let answer = codex_output(app, &run.id, stdout).await?;
        let status = child.wait().await.map_err(|_| "Could not wait for Codex")?;
        group.0 = None;
        if !status.success() || answer.trim().is_empty() {
            return Err(
                "Codex exited without a successful answer. Check its VPS installation and sign-in."
                    .into(),
            );
        }
        Ok::<_, String>(answer)
    })
    .await
    .map_err(|_| "Codex exceeded its 15 minute time limit")??;

    if let Some(verify) = &app.config.verify {
        write_event(
            app,
            &run.id,
            "test_start",
            "Running the configured verification command.",
        )
        .await?;
        let mut test = sandbox(config, &project);
        test.args(["--unshare-net", "--chdir", "/workspace", "--"])
            .args(&verify.command)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = test
            .spawn()
            .map_err(|_| "Could not start the verification command")?;
        let mut group = ProcessGroup(child.id());
        let status = timeout(Duration::from_secs(300), child.wait())
            .await
            .map_err(|_| "Verification timed out")?
            .map_err(|_| "Could not wait for verification")?;
        group.0 = None;
        if !status.success() {
            write_event(app, &run.id, "worker_result", &answer).await?;
            app.notify(
                &run.id,
                "test_failed",
                "Codex changes failed the configured verification command.",
            )
            .await?;
            return Err(format!(
                "Verification failed with exit code {}.",
                status.code().unwrap_or(-1)
            ));
        }
        write_event(app, &run.id, "test_pass", "Verification passed.").await?;
    }
    Ok(answer)
}

fn bounded(value: &str, limit: usize) -> String {
    value.replace('\0', "").chars().take(limit).collect()
}

async fn write_event(app: &App, id: &str, kind: &str, body: &str) -> Result<(), String> {
    db::event(&app.db, id, kind, body)
        .await
        .map_err(|_| "Could not write Codex activity".into())
}

async fn codex_output(
    app: &App,
    id: &str,
    stdout: tokio::process::ChildStdout,
) -> Result<String, String> {
    let mut reader = BufReader::new(stdout);
    let mut answer = String::new();
    let mut event_count = 0;
    let mut line = Vec::new();
    loop {
        let input = reader
            .fill_buf()
            .await
            .map_err(|_| "Could not read Codex event stream")?;
        if input.is_empty() {
            break;
        }
        let end = input.iter().position(|&byte| byte == b'\n');
        let size = end.map_or(input.len(), |index| index + 1);
        if line.len() + size > 1_048_576 {
            return Err("Codex produced an oversized event".into());
        }
        line.extend_from_slice(&input[..size]);
        reader.consume(size);
        if end.is_none() {
            continue;
        }
        let parsed = serde_json::from_slice::<Value>(&line);
        line.clear();
        let Ok(event) = parsed else {
            continue;
        };
        let item = &event["item"];
        let event_type = event["type"].as_str();
        let item_type = item["type"].as_str();
        match (event_type, item_type) {
            (Some("item.completed"), Some("agent_message")) => {
                if let Some(text) = item["text"].as_str() {
                    answer = bounded(text, 24_000);
                    if event_count < 400 {
                        write_event(app, id, "progress", &answer).await?;
                        event_count += 1;
                    }
                }
            }
            (Some("item.started"), Some("command_execution")) if event_count < 400 => {
                let command = item["command"].as_str().unwrap_or("Command started");
                write_event(app, id, "command", &bounded(command, 4000)).await?;
                event_count += 1;
            }
            (Some("item.completed"), Some("command_execution")) if event_count < 400 => {
                let output = item["aggregated_output"].as_str().unwrap_or_default();
                let exit = &item["exit_code"];
                write_event(
                    app,
                    id,
                    "command_output",
                    &format!("Exit {exit}\n{}", bounded(output, 8000)),
                )
                .await?;
                event_count += 1;
                if event_count == 400 {
                    write_event(
                        app,
                        id,
                        "worker",
                        "Command activity limit reached for this run",
                    )
                    .await?;
                }
            }
            _ => {}
        }
    }
    Ok(answer)
}
