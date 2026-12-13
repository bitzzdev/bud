// Orchestration adapters for external coding agents.
//
// BUD owns the task queue, workspace selection, approvals, verification, and
// notifications. Configured agents such as Codex App Server and OpenCode server
// perform the coding through their supported HTTP server interfaces. Native
// session IDs are preserved so a run can be resumed after a browser disconnect
// or a server restart.
//
// The exact request and response shapes for each provider are verified against
// the provider's official documentation before the adapter is considered
// complete. Until that real-service verification happens, the endpoint shapes
// below are documented assumptions and the adapters are treated as
// implementation scaffolding, not finished features.

use crate::{App, db};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::sleep;

/// Kind of external coding agent BUD orchestrates.
pub enum AgentKind {
    CodexAppServer,
    OpenCodeServer,
}

/// Server-side configuration for a coding agent. API keys are kept server-side
/// and are never written to logs, the UI, or worker prompts.
pub struct AgentConfig {
    pub kind: AgentKind,
    pub base: String,
    pub api_key: Option<String>,
    pub model: String,
}

/// Final outcome of an orchestrated agent run.
#[derive(Clone, Debug)]
pub enum AgentOutcome {
    /// The agent finished and produced an answer.
    Completed(String),
    /// The run is paused waiting for owner approval or interruption.
    Paused,
    /// The agent could not complete the task.
    Failed(String),
}

impl AgentConfig {
    fn base(&self) -> String {
        self.base.trim_end_matches('/').to_owned()
    }

    fn build(
        &self,
        client: &reqwest::Client,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> reqwest::RequestBuilder {
        let mut request = client.request(
            method,
            format!("{}/{}", self.base(), path.trim_start_matches('/')),
        );
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        request
    }
}

/// Runs an orchestrated coding agent to completion or until it pauses for
/// owner approval. Events are persisted to the run timeline so they survive
/// browser disconnects and server restarts.
pub async fn run_agent(
    app: &App,
    run: &crate::worker::Run,
    config: &AgentConfig,
    instruction: &str,
) -> Result<AgentOutcome, String> {
    match config.kind {
        AgentKind::CodexAppServer => codex_app_server(app, run, config, instruction).await,
        AgentKind::OpenCodeServer => open_code_server(app, run, config, instruction).await,
    }
}

// ---------------------------------------------------------------------------
// Codex App Server adapter (https://developers.openai.com/codex/app-server)
// ---------------------------------------------------------------------------

async fn codex_app_server(
    app: &App,
    run: &crate::worker::Run,
    config: &AgentConfig,
    instruction: &str,
) -> Result<AgentOutcome, String> {
    let http = &app.http;
    let id = &run.id;
    let directory = run.project.as_str();

    let session = start_codex_session(http, config, directory, instruction).await?;
    app.db
        .execute(
            "UPDATE runs SET agent_runtime_session=$2 WHERE id=$1",
            &[&id, &session],
        )
        .await
        .map_err(|_| "Could not save Codex App Server session".to_string())?;

    stream_codex_events(app, http, config, &session, id, instruction).await
}

async fn start_codex_session(
    http: &reqwest::Client,
    config: &AgentConfig,
    directory: &str,
    instruction: &str,
) -> Result<String, String> {
    let body = json!({
        "title": "BUD run",
        "model": config.model,
        "instructions": instruction,
        "cwd": directory,
    });
    let response = config
        .build(http, reqwest::Method::POST, "sessions", Some(&body))
        .send()
        .await
        .map_err(|_| "Codex App Server session request failed")?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| format!("Codex App Server returned HTTP {}", status.as_u16()))?;
    let session_id = value["id"]
        .as_str()
        .filter(|id| id.starts_with("ses_"))
        .ok_or("Codex App Server did not return a valid session ID")?;
    Ok(session_id.to_owned())
}

async fn stream_codex_events(
    app: &App,
    http: &reqwest::Client,
    config: &AgentConfig,
    session: &str,
    run_id: &str,
    instruction: &str,
) -> Result<AgentOutcome, String> {
    // Send the instruction as the first user message.
    let message_body = json!({
        "content": instruction,
        "role": "user",
    });
    config
        .build(
            http,
            reqwest::Method::POST,
            &format!("sessions/{session}/messages"),
            Some(&message_body),
        )
        .send()
        .await
        .map_err(|_| "Codex App Server message request failed")?;

    // Stream session events and persist them to the run timeline.
    let events_url = format!("sessions/{session}/events");
    let mut response = config
        .build(http, reqwest::Method::GET, &events_url, None)
        .send()
        .await
        .map_err(|_| "Codex App Server event stream failed")?;

    let mut content = String::new();
    let mut pending = Vec::new();
    let mut complete = false;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Codex App Server stream interrupted")?
    {
        // Honor cancellation or pause requested from the dashboard.
        let status = current_status(app, run_id).await?;
        if status == "cancelled" {
            interrupt_codex(http, config, session).await.ok();
            return Ok(AgentOutcome::Failed("Run cancelled by owner".into()));
        }
        if status == "paused" {
            interrupt_codex(http, config, session).await.ok();
            return Ok(AgentOutcome::Paused);
        }

        pending.extend_from_slice(&chunk);
        let mut consumed = 0;
        for line in pending.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            consumed += line.len();
            let line = std::str::from_utf8(line).map_err(|_| "Invalid stream text")?;
            if let Some(data) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") {
                let data = data.trim_start();
                if data == "[DONE]" {
                    complete = true;
                    break;
                }
                if let Ok(frame) = serde_json::from_str::<Value>(data) {
                    if let Some(text) = frame["content_delta"].as_str() {
                        let added = text.chars().filter(|&c| c != '\0').collect::<String>();
                        if !added.is_empty() {
                            content.push_str(&added);
                            db::event(&app.db, run_id, "response_delta", &added)
                                .await
                                .map_err(|_| "Could not record response text")?;
                        }
                    }
                    if frame["type"].as_str() == Some("approval_request") {
                        let request_id = frame["id"].as_str().unwrap_or("").to_owned();
                        let action = frame["action"].as_str().unwrap_or("").to_owned();
                        let resources: Vec<String> = frame["resources"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        db::event(
                            &app.db,
                            run_id,
                            "approval_request",
                            &json!({"id": request_id, "action": action, "resources": resources})
                                .to_string(),
                        )
                        .await
                        .map_err(|_| "Could not record approval request")?;
                        // Pause the run so the owner can approve, decline, or
                        // cancel via /api/runs/{id}/decision, then resume here.
                        let approval =
                            json!({"id": request_id, "action": action, "resources": resources});
                        db::transition(
                            &app.db,
                            run_id,
                            "working",
                            "waiting_approval",
                            "approval_request",
                            "The agent is waiting for your approval.",
                            Some(json!({"approval_request": approval})),
                        )
                        .await
                        .map_err(|_| "Could not pause the run for approval")?;
                        db::notification(
                            &app.db,
                            run_id,
                            "needs_approval",
                            "The agent is waiting for your approval of a tool action. Approve, decline, or cancel to continue.",
                        )
                        .await
                        .map_err(|_| "Could not record approval notification".to_string())?;
                        wait_for_decision(app, run_id).await?;
                        continue;
                    }
                    if frame["type"].as_str() == Some("done") {
                        complete = true;
                        break;
                    }
                }
            }
        }
        pending.drain(..consumed);
        if complete {
            break;
        }
    }

    if !complete {
        return Ok(AgentOutcome::Failed(
            "Codex App Server stream ended before completion".into(),
        ));
    }

    let answer = if content.trim().is_empty() {
        "The agent finished. No visible text was returned.".to_owned()
    } else {
        content
    };
    Ok(AgentOutcome::Completed(answer))
}

async fn interrupt_codex(
    http: &reqwest::Client,
    config: &AgentConfig,
    session: &str,
) -> Result<(), String> {
    config
        .build(
            http,
            reqwest::Method::POST,
            &format!("sessions/{session}/interrupt"),
            None,
        )
        .send()
        .await
        .map_err(|_| "Codex App Server interrupt failed")?;
    Ok(())
}

async fn wait_for_decision(app: &App, run_id: &str) -> Result<(), String> {
    // Poll the run status until the owner decides or the run is cancelled.
    for _ in 0..720 {
        // up to 60 minutes at 5-second intervals
        sleep(Duration::from_secs(5)).await;
        let status = current_status(app, run_id).await?;
        match status.as_str() {
            "delegated" | "working" => return Ok(()),
            "cancelled" => return Err("Run cancelled by owner".into()),
            "failed" | "interrupted" => return Err("Run was interrupted".into()),
            _ => {}
        }
    }
    Err("Owner decision timed out".into())
}

async fn current_status(app: &App, run_id: &str) -> Result<String, String> {
    let row = app
        .db
        .query_opt("SELECT status FROM runs WHERE id=$1", &[&run_id])
        .await
        .map_err(|_| "Could not read run status")?;
    Ok(row
        .map(|row| row.get::<_, String>(0))
        .unwrap_or_else(|| "cancelled".to_owned()))
}

// ---------------------------------------------------------------------------
// OpenCode server adapter (https://opencode.ai/docs/server/)
// ---------------------------------------------------------------------------

async fn open_code_server(
    app: &App,
    run: &crate::worker::Run,
    config: &AgentConfig,
    instruction: &str,
) -> Result<AgentOutcome, String> {
    let http = &app.http;
    let id = &run.id;
    let directory = run.project.as_str();

    let session = start_open_code_session(http, config, directory).await?;
    app.db
        .execute(
            "UPDATE runs SET agent_runtime_session=$2 WHERE id=$1",
            &[&id, &session],
        )
        .await
        .map_err(|_| "Could not save OpenCode server session".to_string())?;

    stream_open_code_events(app, http, config, &session, id, instruction).await
}

async fn start_open_code_session(
    http: &reqwest::Client,
    config: &AgentConfig,
    directory: &str,
) -> Result<String, String> {
    let body = json!({
        "title": "BUD run",
        "model": config.model,
        "cwd": directory,
    });
    let response = config
        .build(http, reqwest::Method::POST, "api/session", Some(&body))
        .send()
        .await
        .map_err(|_| "OpenCode server session request failed")?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| format!("OpenCode server returned HTTP {}", status.as_u16()))?;
    let session_id = value["id"]
        .as_str()
        .ok_or("OpenCode server did not return a session ID")?;
    Ok(session_id.to_owned())
}

async fn stream_open_code_events(
    app: &App,
    http: &reqwest::Client,
    config: &AgentConfig,
    session: &str,
    run_id: &str,
    instruction: &str,
) -> Result<AgentOutcome, String> {
    let message_body = json!({
        "content": instruction,
        "role": "user",
    });
    config
        .build(
            http,
            reqwest::Method::POST,
            &format!("api/session/{session}/message"),
            Some(&message_body),
        )
        .send()
        .await
        .map_err(|_| "OpenCode server message request failed")?;

    let events_url = format!("api/session/{session}/events");
    let mut response = config
        .build(http, reqwest::Method::GET, &events_url, None)
        .send()
        .await
        .map_err(|_| "OpenCode server event stream failed")?;

    let mut content = String::new();
    let mut pending = Vec::new();
    let mut complete = false;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "OpenCode server stream interrupted")?
    {
        let status = current_status(app, run_id).await?;
        if status == "cancelled" {
            return Ok(AgentOutcome::Failed("Run cancelled by owner".into()));
        }
        if status == "paused" {
            return Ok(AgentOutcome::Paused);
        }

        pending.extend_from_slice(&chunk);
        let mut consumed = 0;
        for line in pending.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            consumed += line.len();
            let line = std::str::from_utf8(line).map_err(|_| "Invalid stream text")?;
            if let Some(data) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") {
                let data = data.trim_start();
                if data == "[DONE]" {
                    complete = true;
                    break;
                }
                if let Ok(frame) = serde_json::from_str::<Value>(data) {
                    if let Some(text) = frame["content_delta"].as_str() {
                        let added = text.chars().filter(|&c| c != '\0').collect::<String>();
                        if !added.is_empty() {
                            content.push_str(&added);
                            db::event(&app.db, run_id, "response_delta", &added)
                                .await
                                .map_err(|_| "Could not record response text")?;
                        }
                    }
                    if frame["type"].as_str() == Some("approval_request") {
                        let request_id = frame["id"].as_str().unwrap_or("").to_owned();
                        let action = frame["action"].as_str().unwrap_or("").to_owned();
                        let resources: Vec<String> = frame["resources"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        db::event(
                            &app.db,
                            run_id,
                            "approval_request",
                            &json!({"id": request_id, "action": action, "resources": resources})
                                .to_string(),
                        )
                        .await
                        .map_err(|_| "Could not record approval request")?;
                        let approval =
                            json!({"id": request_id, "action": action, "resources": resources});
                        db::transition(
                            &app.db,
                            run_id,
                            "working",
                            "waiting_approval",
                            "approval_request",
                            "The agent is waiting for your approval.",
                            Some(json!({"approval_request": approval})),
                        )
                        .await
                        .map_err(|_| "Could not pause the run for approval")?;
                        db::notification(
                            &app.db,
                            run_id,
                            "needs_approval",
                            "The agent is waiting for your approval of a tool action. Approve, decline, or cancel to continue.",
                        )
                        .await
                        .map_err(|_| "Could not record approval notification".to_string())?;
                        wait_for_decision(app, run_id).await?;
                        continue;
                    }
                    if frame["type"].as_str() == Some("done") {
                        complete = true;
                        break;
                    }
                }
            }
        }
        pending.drain(..consumed);
        if complete {
            break;
        }
    }

    if !complete {
        return Ok(AgentOutcome::Failed(
            "OpenCode server stream ended before completion".into(),
        ));
    }

    let answer = if content.trim().is_empty() {
        "The agent finished. No visible text was returned.".to_owned()
    } else {
        content
    };
    Ok(AgentOutcome::Completed(answer))
}
