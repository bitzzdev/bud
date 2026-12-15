use crate::App;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

mod client;
pub(crate) mod models;
pub mod references;
pub use client::{password, ready};
use client::{read, request};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub url: String,
    pub project_root: PathBuf,
    #[serde(default)]
    pub allow_selected_projects: bool,
}

impl Config {
    pub fn validate(&self) -> Result<(), &'static str> {
        let url = reqwest::Url::parse(&self.url).map_err(|_| "Invalid BUD Agent URL")?;
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.port().is_none()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !self.project_root.is_absolute()
        {
            return Err("BUD Agent requires a 127.0.0.1 HTTP origin and an absolute project_root");
        }
        Ok(())
    }
}

pub fn project(app: &App, path: &str) -> Result<Option<PathBuf>, String> {
    let Some(config) = &app.config.agent_runtime else {
        return Ok(None);
    };
    let Some(path) = app.config.approved_project(path)? else {
        return Ok(None);
    };
    if config.allow_selected_projects {
        return Ok(Some(path));
    }
    let root = config
        .project_root
        .canonicalize()
        .map_err(|_| "BUD Agent project root is unavailable")?;
    Ok(path.starts_with(root).then_some(path))
}

fn selected_project(app: &App, selection: &str) -> Result<PathBuf, String> {
    if app.config.agent_runtime.is_none() {
        return Err("BUD Agent is unavailable".into());
    }
    let directory = app
        .config
        .project(selection.trim())?
        .ok_or("Select a project workspace first")?;
    project(
        app,
        directory.to_str().ok_or("Invalid workspace directory")?,
    )?
    .ok_or_else(|| "This workspace is outside the configured BUD Agent project root".into())
}

pub async fn session(app: &App, id: &str) -> Result<Option<String>, String> {
    app.db
        .query_opt("SELECT agent_runtime_session FROM runs WHERE id=$1", &[&id])
        .await
        .map(|row| row.and_then(|row| row.get(0)))
        .map_err(|_| "Could not read BUD Agent session link".into())
}

pub async fn stop(app: &App, id: &str) -> Result<(), String> {
    if let Some(session) = session(app, id).await? {
        request(
            app,
            reqwest::Method::POST,
            &format!("/api/session/{session}/interrupt"),
            None,
        )
        .await?;
    }
    Ok(())
}

pub async fn permissions(app: &App, id: &str) -> Result<Value, String> {
    let session = session(app, id)
        .await?
        .ok_or("Run has no BUD Agent session")?;
    let response = read(
        request(
            app,
            reqwest::Method::GET,
            &format!("/api/session/{session}/permission"),
            None,
        )
        .await?,
    )
    .await?;
    let data = response["data"]
        .as_array()
        .ok_or("BUD Agent did not return permission requests")?;
    Ok(
        json!({"data":data.iter().map(|entry|json!({"id":entry["id"],"action":entry["action"],"resources":entry["resources"]})).collect::<Vec<_>>()}),
    )
}

pub async fn reply(app: &App, id: &str, permission: &str, decision: &str) -> Result<(), String> {
    if !["once", "always", "reject"].contains(&decision)
        || permission.len() > 100
        || !permission
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        || permission.is_empty()
    {
        return Err("Invalid permission request or decision".into());
    }
    let session = session(app, id)
        .await?
        .ok_or("Run has no BUD Agent session")?;
    request(
        app,
        reqwest::Method::POST,
        &format!("/api/session/{session}/permission/{permission}/reply"),
        Some(json!({"decision":decision})),
    )
    .await?;
    Ok(())
}

pub async fn run(
    app: &App,
    id: &str,
    path: &str,
    provider: &str,
    model: &str,
    prompt: &str,
) -> Result<String, String> {
    let directory =
        project(app, path)?.ok_or("Select a project inside the configured BUD Agent root")?;
    let variant: String = app
        .db
        .query_one("SELECT effort FROM runs WHERE id=$1", &[&id])
        .await
        .map_err(|_| "Could not read run model effort")?
        .get(0);
    let (selected, managed) = models::resolve(app, &directory, provider, model, &variant).await?;
    let existing = session(app, id).await?;
    let session = if let Some(session) = existing {
        if managed {
            request(
                app,
                reqwest::Method::POST,
                &format!("/api/session/{session}/model"),
                Some(json!({"model": selected})),
            )
            .await?;
        }
        session
    } else {
        let title: String = prompt.chars().take(80).collect();
        let result = read(
            request(
                app,
                reqwest::Method::POST,
                "/api/session",
                Some(json!({
                    "title":title,"location":{"directory":directory},"model":selected
                })),
            )
            .await?,
        )
        .await?;
        let session = result["data"]["id"]
            .as_str()
            .filter(|s| {
                s.starts_with("ses_") && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
            .ok_or("BUD Agent did not return a valid session ID")?;
        app.db
            .execute(
                "UPDATE runs SET agent_runtime_session=$2 WHERE id=$1",
                &[&id, &session],
            )
            .await
            .map_err(|_| "Could not save BUD Agent session link")?;
        session.to_owned()
    };
    let note = app
        .db
        .query_opt(
            "SELECT id,body FROM events WHERE run_id=$1 AND kind='owner' ORDER BY id DESC LIMIT 1",
            &[&id],
        )
        .await
        .map_err(|_| "Could not load follow-up")?;
    let (sequence, text) = note
        .map(|row| (row.get::<_, i64>(0), row.get::<_, String>(1)))
        .unwrap_or((0, prompt.to_owned()));
    let durable_id = format!("msg_{}_{sequence}", id.replace('-', ""));
    let path = format!("/api/session/{session}");
    let mut skills: Vec<String> = app
        .db
        .query_one("SELECT agent_runtime_skills FROM runs WHERE id=$1", &[&id])
        .await
        .map_err(|_| "Could not load BUD Agent skill attachments")?
        .get(0);
    skills.extend(
        references::skill_ids(
            app,
            directory.to_str().ok_or("Invalid project directory")?,
            &text,
        )
        .await?,
    );
    skills.sort_unstable();
    skills.dedup();
    let skills: Vec<_> = skills.into_iter().map(|id| json!({"id":id})).collect();
    let files = references::files(app, &directory, &text).await?;
    let mut payload = json!({"id":durable_id,"text":text,"skills":skills,"files":files});
    let turn = submit_turn(app, id, &path, &durable_id, payload.clone()).await?;
    if !can_use_default(&turn) {
        return final_reply(&turn);
    }
    let Some(default) = configured_default(app, &directory).await? else {
        return Err("The selected model is unavailable and BUD Agent has no default model configured. Set its model setting and try again.".into());
    };
    request(
        app,
        reqwest::Method::POST,
        &format!("{path}/model"),
        Some(json!({"model": default})),
    )
    .await?;
    crate::db::event(
        &app.db,
        id,
        "phase",
        "The selected model or effort is unavailable. Retrying with BUD Agent’s configured default.",
    )
    .await
    .map_err(|_| "Could not record the default model fallback")?;
    // Both prompt IDs are durable across worker restarts, including the retry.
    let retry_id = format!("{durable_id}_default");
    payload["id"] = json!(retry_id);
    final_reply(&submit_turn(app, id, &path, &retry_id, payload).await?)
}

async fn submit_turn(
    app: &App,
    id: &str,
    path: &str,
    prompt_id: &str,
    payload: Value,
) -> Result<Vec<Value>, String> {
    let still_working: bool = app
        .db
        .query_one("SELECT status='working' FROM runs WHERE id=$1", &[&id])
        .await
        .map_err(|_| "Could not read run state")?
        .get(0);
    if !still_working {
        return Err("Run is no longer active".into());
    }
    request(
        app,
        reqwest::Method::POST,
        &format!("{path}/prompt"),
        Some(payload),
    )
    .await?;
    let _ = crate::db::event(&app.db, id, "phase", "BUD Agent is running the session.").await;
    let _ = crate::db::event(&app.db, id, "response_start", "").await;
    let session = path.trim_start_matches("/api/session/");
    let wait_path = format!("/api/experimental/session/{session}/wait");
    let wait = request(app, reqwest::Method::POST, &wait_path, None);
    tokio::pin!(wait);
    let mut projection = Projection::default();
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tokio::select! {
            result = &mut wait => { result?; break; }
            _ = tick.tick() => {
                let rows = messages(app, path).await?;
                if let Some(turn) = current_turn(&rows, prompt_id) {
                    projection.record(app, id, turn).await?;
                }
            }
        }
    }
    let rows = messages(app, path).await?;
    let turn = current_turn(&rows, prompt_id).ok_or("BUD Agent has not delivered this prompt")?;
    projection.record(app, id, turn).await?;
    Ok(turn.to_vec())
}

fn can_use_default(turn: &[Value]) -> bool {
    turn.iter()
        .find(|message| message["type"] == "idle")
        .is_some_and(|idle| {
            idle["outcome"] == "failed"
                && matches!(
                    idle["error"]["type"].as_str(),
                    Some("provider.no-route" | "provider.unknown")
                )
        })
        && !turn
            .iter()
            .filter(|message| message["type"] == "assistant")
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .any(|part| part["type"] == "tool" || part["type"] == "text")
}

async fn configured_default(
    app: &App,
    directory: &std::path::Path,
) -> Result<Option<Value>, String> {
    let documents = config_documents(app, directory).await?;
    Ok(documents.iter().rev().find_map(|document| {
        if document["type"] != "document" {
            return None;
        }
        default_model_ref(&document["info"]["model"])
    }))
}

async fn config_documents(app: &App, directory: &std::path::Path) -> Result<Vec<Value>, String> {
    let query = reqwest::Url::parse_with_params(
        "http://127.0.0.1/api/config",
        [("location[directory]", directory.to_string_lossy())],
    )
    .map_err(|_| "Invalid workspace directory")?;
    let endpoint = format!("/api/config?{}", query.query().unwrap_or_default());
    let documents = read(request(app, reqwest::Method::GET, &endpoint, None).await?).await?;
    documents
        .as_array()
        .cloned()
        .ok_or_else(|| "BUD Agent did not return its configuration".into())
}

fn default_model_ref(setting: &Value) -> Option<Value> {
    let (provider, model, variant) = if let Some(value) = setting.as_str() {
        let (provider, model) = value.split_once('/')?;
        let (model, variant) = model
            .split_once('#')
            .map_or((model, None), |(id, effort)| (id, Some(effort)));
        (provider, model, variant)
    } else {
        (
            setting["providerID"].as_str()?,
            setting["model"].as_str()?,
            setting["variant"].as_str(),
        )
    };
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    let mut model = json!({"providerID": provider, "id": model});
    if let Some(variant) = variant.filter(|variant| !variant.is_empty()) {
        model["variant"] = json!(variant);
    }
    Some(model)
}

fn final_reply(turn: &[Value]) -> Result<String, String> {
    // The v2 runtime records terminal outcomes as idle messages, even if model
    // selection or provider initialization failed before an assistant existed.
    let idle = turn.iter().find(|message| message["type"] == "idle");
    if let Some(idle) = idle {
        match idle["outcome"].as_str() {
            Some("failed") => return Err(provider_failure(&idle["error"]).into()),
            Some("interrupted") => {
                return Err(
                    "BUD Agent interrupted this response. Send a follow-up to continue.".into(),
                );
            }
            _ => {}
        }
    }
    let mut completed_tool = false;
    let assistants = turn.iter().filter(|message| message["type"] == "assistant");
    for (index, message) in assistants.enumerate() {
        if idle.is_none() && index == 0 && message["error"].is_object() {
            return Err(provider_failure(&message["error"]).into());
        }
        if message["error"].is_object() {
            continue;
        }
        let Some(parts) = message["content"].as_array() else {
            continue;
        };
        let reply: String = parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .filter(|&c| c != '\0')
            .take(24000)
            .collect();
        if !reply.trim().is_empty() {
            return Ok(reply);
        }
        completed_tool |= parts
            .iter()
            .any(|part| part["type"] == "tool" && part["state"]["status"] == "completed");
    }
    if completed_tool && idle.is_some_and(|message| message["outcome"] == "succeeded") {
        return Ok("BUD Agent finished its tool calls. The model did not send a final summary. See Run activity for the tools it used.".into());
    }
    Err("The selected model returned no visible text or completed tool calls. Send a follow-up or choose another model.".into())
}

fn provider_failure(error: &Value) -> &'static str {
    // Provider error bodies can carry request details. Only use classified
    // types and HTTP status codes in dashboard activity.
    match (error["type"].as_str(), error["status"].as_u64()) {
        (Some("provider.no-route" | "provider.unknown"), _) => {
            "The selected provider, model, or reasoning effort is unavailable in BUD Agent. Check the agent’s provider configuration or choose another model."
        }
        (Some("provider.auth"), _) | (_, Some(401 | 403)) => {
            "The provider rejected BUD Agent’s credentials or access. Check the agent’s API key and access to the selected model."
        }
        (
            Some(
                "provider.quota"
                | "provider.free-limit"
                | "provider.budget-limit"
                | "provider.go-limit"
                | "provider.rate-limit",
            ),
            _,
        )
        | (_, Some(402 | 429)) => {
            "The provider reported a rate, usage, or billing limit. Try again later or choose another model."
        }
        (Some("provider.content-filter"), _) => {
            "The provider stopped this response because of its content filter."
        }
        (Some("provider.timeout" | "provider.transport" | "provider.unreachable"), _) => {
            "BUD Agent could not reach the model provider or the request timed out. Check the provider connection and try again."
        }
        (Some("provider.invalid-request" | "provider.unsupported-operation"), _)
        | (_, Some(404)) => {
            "The provider rejected this model or request. Check the model ID and its supported reasoning effort, or choose another model."
        }
        (Some("provider.invalid-output"), _) => {
            "The provider returned an incomplete or unsupported response. Try again or choose another model."
        }
        (Some("provider.internal"), _) | (_, Some(500..=599)) => {
            "The model provider reported a server error. Try again later or choose another model."
        }
        (Some("permission.rejected"), _) => {
            "BUD Agent stopped because a required permission was denied."
        }
        _ => "BUD Agent reported a runtime error. Check the VPS agent log for details.",
    }
}

#[cfg(test)]
mod reply_tests {
    use super::{can_use_default, default_model_ref, final_reply};
    use serde_json::json;

    #[test]
    fn default_retry_requires_a_route_error_before_visible_work() {
        let idle = json!({"type":"idle","outcome":"failed","error":{"type":"provider.no-route"}});
        assert!(can_use_default(std::slice::from_ref(&idle)));
        assert!(!can_use_default(&[
            idle,
            json!({"type":"assistant","content":[{"type":"tool"}]})
        ]));
        assert!(!can_use_default(&[
            json!({"type":"idle","outcome":"failed","error":{"type":"provider.auth"}})
        ]));
        assert_eq!(
            default_model_ref(&json!("router/org/model#low")),
            Some(json!({"providerID":"router","id":"org/model","variant":"low"}))
        );
        assert_eq!(
            default_model_ref(&json!({"providerID":"router","model":"org/model"})),
            Some(json!({"providerID":"router","id":"org/model"}))
        );
    }

    #[test]
    fn idle_failure_takes_precedence_over_partial_text() {
        let idle = json!({"type":"idle","outcome":"failed","error":{
            "type":"provider.no-route","message":"private provider diagnostic","response":{"body":"secret"}
        }});
        let partial = json!({"type":"assistant","content":[{"type":"text","text":"Starting…"}]});
        for messages in [vec![idle.clone()], vec![idle, partial]] {
            let failure = final_reply(&messages).unwrap_err();
            assert!(failure.contains("unavailable in BUD Agent"));
            assert!(!failure.contains("private") && !failure.contains("secret"));
        }
    }

    #[test]
    fn successful_tool_only_turn_has_a_result() {
        let messages = [
            json!({"type":"idle","outcome":"succeeded"}),
            json!({"type":"assistant","content":[{"type":"tool","state":{"status":"completed"}}]}),
        ];
        assert!(
            final_reply(&messages)
                .unwrap()
                .contains("finished its tool calls")
        );
    }
}

#[derive(Default)]
struct Projection {
    tools: std::collections::HashSet<String>,
    visible: std::collections::HashMap<String, usize>,
}

impl Projection {
    async fn record(&mut self, app: &App, id: &str, turn: &[Value]) -> Result<(), String> {
        for message in turn
            .iter()
            .rev()
            .filter(|message| message["type"] == "assistant")
        {
            let Some(content) = message["content"].as_array() else {
                continue;
            };
            for (index, part) in content.iter().enumerate() {
                let key = format!("{}:{index}", message["id"]);
                if part["type"] == "text"
                    && let Some(text) = part["text"].as_str()
                {
                    let position = self.visible.entry(key).or_default();
                    if let Some(delta) = text.get(*position..)
                        && !delta.is_empty()
                    {
                        let safe: String =
                            delta.chars().filter(|&c| c != '\0').take(24000).collect();
                        crate::db::event(&app.db, id, "response_delta", &safe)
                            .await
                            .map_err(|_| "Could not save streamed BUD Agent response")?;
                        *position = text.len();
                    }
                } else if part["type"] == "tool" && self.tools.insert(key) {
                    let label: String = part["name"]
                        .as_str()
                        .unwrap_or("BUD Agent tool")
                        .chars()
                        .filter(|&c| c != '\0')
                        .take(250)
                        .collect();
                    crate::db::event(&app.db, id, "tool", &label)
                        .await
                        .map_err(|_| "Could not save BUD Agent tool call")?;
                }
            }
        }
        Ok(())
    }
}

async fn messages(app: &App, path: &str) -> Result<Vec<Value>, String> {
    let response = read(
        request(
            app,
            reqwest::Method::GET,
            &format!("{path}/message?limit=100&order=desc"),
            None,
        )
        .await?,
    )
    .await?;
    response["data"]
        .as_array()
        .cloned()
        .ok_or("BUD Agent did not return session messages".into())
}

fn current_turn<'a>(rows: &'a [Value], prompt: &str) -> Option<&'a [Value]> {
    rows.iter()
        .position(|message| message["id"] == prompt)
        .map(|index| &rows[..index])
}

pub async fn skills(app: &App, path: &str) -> Result<Value, String> {
    let directory = selected_project(app, path)?;
    let query = reqwest::Url::parse_with_params(
        "http://127.0.0.1/api/skill",
        [("location[directory]", directory.to_string_lossy())],
    )
    .map_err(|_| "Invalid workspace directory")?;
    let endpoint = format!("/api/skill?{}", query.query().unwrap_or_default());
    let result = read(request(app, reqwest::Method::GET, &endpoint, None).await?).await?;
    let skills = result["data"]
        .as_array()
        .ok_or("BUD Agent did not return a skill list")?;
    Ok(
        json!({"skills":skills.iter().map(|item|json!({"id":item["id"],"name":item["name"],"description":item["description"]})).collect::<Vec<_>>()}),
    )
}

pub async fn configure(app: &App, patch: Value) -> Result<(), String> {
    request(
        app,
        reqwest::Method::PATCH,
        "/api/experimental/config",
        Some(patch),
    )
    .await?;
    Ok(())
}
