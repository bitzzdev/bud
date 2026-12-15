use crate::{
    App, agents, artifact::Artifact, command_review, db, provider, push, settings, skill_sources,
    skills,
};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State, ws::WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{
        Html, IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{delete, get, patch, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    convert::Infallible,
    io::{self, Read},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

type Failure = (StatusCode, Json<Value>);
type Api = Result<Json<Value>, Failure>;

fn error(status: StatusCode, message: &str) -> Failure {
    (status, Json(json!({"error":message})))
}
fn unavailable(_: tokio_postgres::Error) -> Failure {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Database temporarily unavailable",
    )
}
fn invalid(message: &str) -> Failure {
    error(StatusCode::BAD_REQUEST, message)
}
fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token))
}

pub fn hash_password() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = String::new();
    io::stdin().take(1026).read_to_string(&mut input)?;
    let value = input.trim_end_matches(['\r', '\n']);
    if value.len() < 12 || value.len() > 1024 {
        return Err("Password must be 12–1024 bytes".into());
    }
    let salt =
        SaltString::encode_b64(Uuid::new_v4().as_bytes()).map_err(|_| "Could not generate salt")?;
    let encoded = Argon2::default()
        .hash_password(value.as_bytes(), &salt)
        .map_err(|_| "Could not hash password")?;
    println!("{encoded}");
    Ok(())
}

#[derive(Clone)]
struct Web {
    app: Arc<App>,
    password_hash: Arc<str>,
    login_lock: Arc<tokio::sync::Mutex<()>>,
    terminals: Arc<tokio::sync::Semaphore>,
    dashboard: bool,
    tui: bool,
    push: Option<push::Push>,
}

pub async fn initialize(app: &App) -> Result<(), tokio_postgres::Error> {
    app.db.batch_execute(include_str!("schema.sql")).await?;
    settings::migrate_kilo_gateway(&app.db).await
}

pub async fn serve(
    app: Arc<App>,
    dashboard: bool,
    tui: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let password = std::env::var("DESK_PASSWORD_HASH")?;
    let parsed = PasswordHash::new(&password).map_err(|_| "Invalid DESK_PASSWORD_HASH")?;
    if parsed.algorithm.as_str() != "argon2id" {
        return Err("Use hash-password to generate an Argon2id hash".into());
    }
    initialize(&app).await?;
    let push = app.push.clone();
    let state = Web {
        app,
        password_hash: password.into(),
        login_lock: Default::default(),
        terminals: Arc::new(tokio::sync::Semaphore::new(8)),
        dashboard,
        tui,
        push,
    };
    let router = Router::new()
        .route("/capabilities", get(capabilities))
        .route(
            "/",
            get(|| async { Html(include_str!("../ui/index.html")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../ui/app.js"),
                )
            }),
        )
        .route(
            "/inter.woff2",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "font/woff2")],
                    include_bytes!("../ui/vendor/inter.woff2").as_slice(),
                )
            }),
        )
        .route(
            "/folds.png",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/png")],
                    include_bytes!("../ui/folds.png").as_slice(),
                )
            }),
        )
        .route(
            "/app.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../ui/app.css"),
                )
            }),
        )
        .route(
            "/settings.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../ui/settings.js"),
                )
            }),
        )
        .route(
            "/workspace.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../ui/workspace.js"),
                )
            }),
        )
        .route(
            "/terminal.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../ui/terminal.js"),
                )
            }),
        )
        .route(
            "/vendor/xterm.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../ui/vendor/xterm.js"),
                )
            }),
        )
        .route(
            "/vendor/xterm-fit.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../ui/vendor/xterm-fit.js"),
                )
            }),
        )
        .route(
            "/vendor/xterm.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../ui/vendor/xterm.css"),
                )
            }),
        )
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/setup", get(setup))
        .route("/api/runtime/skills", get(agent_runtime_skills))
        .route("/api/runtime/files", get(agent_runtime_files))
        .route("/api/runtime/config", post(configure_agent_runtime))
        .route(
            "/api/runtime/provider/{provider}/{operation}",
            post(runtime_provider),
        )
        .route(
            "/api/runtime/provider/{provider}/chat/completions",
            post(runtime_chat),
        )
        .route("/api/models/{provider}", get(models))
        .route("/api/runs", get(runs).post(create))
        .route("/api/runs/{id}", get(detail))
        .route("/api/runs/{id}/events", get(events))
        .route("/api/runs/{id}/decision", post(decide))
        .route(
            "/api/runs/{id}/permissions",
            get(agent_runtime_permissions).post(agent_runtime_reply),
        )
        .route("/api/runs/{id}/followup", post(followup))
        .route("/api/runs/{id}/collaborators", post(add_collaborator))
        .route("/api/runs/{id}/rename", patch(rename_run))
        .route("/api/runs/{id}", delete(delete_run))
        .route(
            "/api/project-policy",
            get(project_policy).post(save_project_policy),
        )
        .route("/api/settings", get(get_settings).post(set_preferences))
        .route("/api/settings/{provider}", post(save_provider))
        .route("/api/providers", post(create_provider))
        .route("/api/workspaces", get(workspaces))
        .route("/api/workspaces/recent", get(recent_workspaces))
        .route("/api/inbox", get(inbox))
        .route("/api/inbox/{id}/read", post(mark_notification_read))
        .route("/api/push/public-key", get(push_public_key))
        .route("/api/push/subscribe", post(push_subscribe))
        .route("/api/push/unsubscribe", post(push_unsubscribe))
        .route(
            "/api/command-review",
            get(review_status).post(set_review_status),
        )
        .route("/api/skills", get(list_skills).post(save_skill))
        .route("/api/skill-sources", post(save_sources))
        .route("/api/agents", get(list_agents).post(save_agent))
        .route("/api/skill-supervisor", post(save_supervisor))
        .route("/api/terminal", get(open_terminal))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state.clone(), boundary));
    let listener = tokio::net::TcpListener::bind(&state.app.config.bind).await?;
    println!("Web API listening on {}", listener.local_addr()?);
    axum::serve(listener, router).await?;
    Ok(())
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| {
            part.trim()
                .strip_prefix("desk_session=")
                .filter(|token| token.len() == 72)
        })
}

pub(crate) async fn session(db: &tokio_postgres::Client, token: &str) -> Result<bool, Failure> {
    Ok(db
        .query_opt(
            "SELECT 1 FROM sessions WHERE token_hash=$1 AND expires>now()",
            &[&hash(token)],
        )
        .await
        .map_err(unavailable)?
        .is_some())
}

async fn boundary(State(web): State<Web>, request: Request, next: Next) -> Response {
    if request.uri().path().starts_with("/api/runtime/provider/") {
        return next.run(request).await;
    }
    let headers = request.headers();
    let origin = &web.app.config.origin;
    let expected_host = origin.split_once("://").map(|(_, host)| host);
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != expected_host
        || (matches!(request.method().as_str(), "POST" | "PATCH" | "DELETE")
            && headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(origin))
    {
        return error(StatusCode::FORBIDDEN, "Request origin rejected").into_response();
    }
    let path = request.uri().path();
    if !web.dashboard && path != "/capabilities" && !path.starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if path.starts_with("/api/") && path != "/api/login" {
        let valid = match cookie(headers) {
            Some(token) => session(&web.app.db, token).await,
            None => Ok(false),
        };
        match valid {
            Ok(true) => {}
            Ok(false) => {
                return error(StatusCode::UNAUTHORIZED, "Sign in to continue").into_response();
            }
            Err(failure) => return failure.into_response(),
        }
    }
    let socket_origin = if let Some(host) = origin.strip_prefix("https://") {
        format!("wss://{host}")
    } else {
        format!("ws://{}", origin.trim_start_matches("http://"))
    };
    let csp = HeaderValue::from_str(&format!("default-src 'self'; connect-src 'self' {socket_origin}; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"))
        .unwrap_or_else(|_| HeaderValue::from_static("default-src 'none'"));
    let mut response = next.run(request).await;
    response.headers_mut().extend([
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (header::CONTENT_SECURITY_POLICY, csp),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ),
    ]);
    response
}

#[derive(Deserialize)]
struct Login {
    email: String,
    password: String,
}

async fn login(State(web): State<Web>, Json(input): Json<Login>) -> Result<Response, Failure> {
    if input.password.len() > 1024 || input.email.len() > 320 {
        return Err(invalid("Invalid sign-in details"));
    }
    let guard = web.login_lock.lock().await;
    let db = &web.app.db;
    db.execute(
        "DELETE FROM login_attempts WHERE attempted_at<now()-interval '10 minutes'",
        &[],
    )
    .await
    .map_err(unavailable)?;
    let attempts: i64 = db
        .query_one("SELECT count(*) FROM login_attempts", &[])
        .await
        .map_err(unavailable)?
        .get(0);
    if attempts >= 10 {
        return Err(error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many sign-in attempts. Try again in ten minutes.",
        ));
    }
    db.execute("INSERT INTO login_attempts DEFAULT VALUES", &[])
        .await
        .map_err(unavailable)?;
    let password_hash = web.password_hash.clone();
    let email_matches = input
        .email
        .trim()
        .eq_ignore_ascii_case(web.app.config.owner_email.trim());
    let verified = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&password_hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(input.password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(|_| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in temporarily unavailable",
        )
    })?;
    if !verified || !email_matches {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Incorrect email or password",
        ));
    }
    db.execute("DELETE FROM login_attempts", &[])
        .await
        .map_err(unavailable)?;
    drop(guard);
    let token = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
    db.execute("DELETE FROM sessions WHERE expires<=now()", &[])
        .await
        .map_err(unavailable)?;
    db.execute(
        "INSERT INTO sessions VALUES ($1,now()+interval '12 hours')",
        &[&hash(&token)],
    )
    .await
    .map_err(unavailable)?;
    Ok((
        [(header::SET_COOKIE, session_cookie(&web, &token, 43_200))],
        Json(json!({"signed_in":true})),
    )
        .into_response())
}

fn session_cookie(web: &Web, value: &str, age: u32) -> String {
    let secure = if web.app.config.local() {
        ""
    } else {
        "; Secure"
    };
    format!("desk_session={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}")
}

async fn logout(State(web): State<Web>, headers: HeaderMap) -> Result<Response, Failure> {
    if let Some(token) = cookie(&headers) {
        web.app
            .db
            .execute("DELETE FROM sessions WHERE token_hash=$1", &[&hash(token)])
            .await
            .map_err(unavailable)?;
    }
    Ok((
        [(header::SET_COOKIE, session_cookie(&web, "", 0))],
        Json(json!({"signed_in":false})),
    )
        .into_response())
}

async fn setup(State(web): State<Web>) -> Json<Value> {
    let config = &web.app.config;
    Json(json!({
        "providers":config.providers.iter().map(|p|json!({"id":p.id,"name":p.name})).collect::<Vec<_>>(),
        "agent_runtime":config.agent_runtime.is_some(),"terminal":crate::terminal::available(&web.app),"native":config.native.is_some(),"codex":config.codex.is_some(),"openai":config.openai_worker.is_some()
    }))
}

async fn runtime_chat(
    State(web): State<Web>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    crate::agent_runtime::models::forward(&web.app, &provider, "chat/completions", &headers, body)
        .await
}

async fn runtime_provider(
    State(web): State<Web>,
    Path((provider, operation)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if operation != "responses" {
        return StatusCode::NOT_FOUND.into_response();
    }
    crate::agent_runtime::models::forward(&web.app, &provider, &operation, &headers, body).await
}

async fn models(State(web): State<Web>, Path(id): Path<String>) -> Api {
    let p = settings::resolve(&web.app, &id)
        .await
        .map_err(|e| error(StatusCode::BAD_REQUEST, &e))?;
    provider::models(&web.app.http, &p)
        .await
        .map(Json)
        .map_err(|e| error(StatusCode::BAD_GATEWAY, &e))
}

async fn runs(State(web): State<Web>) -> Api {
    let query = format!(
        "SELECT {}, project FROM runs ORDER BY
            CASE WHEN status IN ('working','planning','interrupting','delegated','queued','waiting_approval','paused') THEN 0 ELSE 1 END,
            created_at DESC LIMIT 100",
        db::RUN_FIELDS
    );
    let rows = web.app.db.query(&query, &[]).await.map_err(unavailable)?;
    Ok(Json(json!({"runs":rows.into_iter().map(|row| {
            let agent: String = row.get(7);
            let project: String = row.get(8);
            let mut run = db::run(row);
            run["agent"] = json!(agent);
            run["project"] = json!(project);
            run
        }).collect::<Vec<_>>(), "max_main_agents":web.app.config.max_main_agents})))
}

#[derive(Deserialize)]
struct Collaborator {
    name: String,
    objective: String,
}

impl Collaborator {
    fn valid(&self) -> bool {
        let fields = [(&self.name, 120), (&self.objective, 4000)];
        fields.into_iter().all(|(text, size)| {
            !text.trim().is_empty() && text.len() <= size && !text.contains('\0')
        })
    }
}

async fn add_collaborator(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(input): Json<Collaborator>,
) -> Api {
    if !input.valid() {
        return Err(invalid("Enter a sub-agent name and assignment"));
    }
    if !crate::agents::assign(&web.app, &id, input.name.trim(), input.objective.trim())
        .await
        .map_err(unavailable)?
    {
        return Err(error(
            StatusCode::CONFLICT,
            "Add sub-agents to a run that is active or waiting to start",
        ));
    }
    Ok(Json(json!({"queued":true})))
}

#[derive(Deserialize)]
struct Create {
    provider: String,
    model: String,
    prompt: String,
    #[serde(default)]
    project: String,
    artifact: Option<Artifact>,
    #[serde(default)]
    room: String,
    #[serde(default)]
    collaborators: Vec<Collaborator>,
    #[serde(default)]
    effort: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    #[serde(alias = "opencode_skills")]
    agent_runtime_skills: Vec<String>,
}

async fn create(State(web): State<Web>, Json(input): Json<Create>) -> Api {
    if input
        .collaborators
        .iter()
        .any(|collaborator| !collaborator.valid())
    {
        return Err(invalid("Enter a name and assignment for each sub-agent"));
    }
    let collaborators = json!(
        input
            .collaborators
            .iter()
            .map(|item| json!({"name":item.name.trim(),"objective":item.objective.trim()}))
            .collect::<Vec<_>>()
    );
    let prompt = input.prompt.trim();
    let model = input.model.trim();
    if prompt.is_empty()
        || prompt.len() > 24_000
        || model.is_empty()
        || model.len() > 512
        || !settings::presets(&web.app)
            .await
            .map_err(unavailable)?
            .iter()
            .any(|item| item.id == input.provider)
    {
        return Err(invalid(
            "Choose a provider and model and enter a prompt within the size limit",
        ));
    }
    let project = web
        .app
        .config
        .project(input.project.trim())
        .map_err(invalid)?;
    let project = project
        .as_deref()
        .and_then(std::path::Path::to_str)
        .unwrap_or("");
    if !input.agent_runtime_skills.is_empty() {
        if input.artifact.is_some()
            || input.agent_runtime_skills.len() > 32
            || input.agent_runtime_skills.iter().any(|item| {
                item.is_empty() || item.len() > 255 || item.chars().any(char::is_control)
            })
        {
            return Err(invalid(
                "Select up to 32 BUD Agent skills for a run without an artifact",
            ));
        }
        let catalog = crate::agent_runtime::skills(&web.app, project)
            .await
            .map_err(|message| invalid(&message))?;
        let available = catalog["skills"]
            .as_array()
            .ok_or(invalid("BUD Agent skills are unavailable"))?;
        if !input
            .agent_runtime_skills
            .iter()
            .all(|id| available.iter().any(|item| item["id"] == *id))
        {
            return Err(invalid(
                "One of the selected skills is unavailable in this project",
            ));
        }
    }
    if let Some(artifact) = &input.artifact {
        artifact.validate().map_err(invalid)?;
    }
    validate_room(&input.room)?;
    if !["", "minimal", "low", "medium", "high", "on"].contains(&input.effort.as_str()) {
        return Err(invalid("Select a valid reasoning effort"));
    }
    let known_agent = match input.agent.as_str() {
        "" => true,
        "codex_cli" => web.app.config.codex.is_some(),
        agent => web.app.config.agents.iter().any(|item| item.kind == agent),
    };
    if !known_agent {
        return Err(invalid("Select a configured agent for this run"));
    }
    if input.agent == "codex_cli" && (project.is_empty() || input.artifact.is_some()) {
        return Err(invalid(
            "Choose a project and remove release attachments for Codex CLI runs",
        ));
    }
    if !input.effort.is_empty() {
        let format = settings::effort_format(&web.app, &input.provider)
            .await
            .map_err(unavailable)?;
        let supported = match format.as_str() {
            "standard" | "router" => input.effort != "on",
            "thinking" => input.effort == "on",
            _ => false,
        };
        if !supported {
            return Err(invalid("Select a reasoning mode supported by the provider"));
        }
    }
    let artifact = input.artifact.map(|artifact| json!(artifact));
    let id = Uuid::new_v4().to_string();
    web.app.db.execute(
        "WITH added AS (INSERT INTO runs (id,status,provider,model,prompt,project,artifact,room,effort,agent_runtime_skills,agent) VALUES ($1,'queued',$2,$3,$4,$5,$6,$7,$9,$10,$11) RETURNING id)
         , remembered AS (
            INSERT INTO preferences (singleton,provider,model)
            SELECT true,$2,$3 FROM added
            ON CONFLICT (singleton) DO UPDATE SET provider=EXCLUDED.provider,model=EXCLUDED.model
         )
         , team AS (
            INSERT INTO run_collaborators(run_id,name,objective)
            SELECT added.id,c.name,c.objective FROM added CROSS JOIN jsonb_to_recordset($8) AS c(name text,objective text)
            RETURNING run_id,name,objective
         )
         INSERT INTO events (run_id,kind,body)
         SELECT id,'queued','Run queued on the VPS' FROM added UNION ALL
         SELECT run_id,'collaborator',name || ' · Assigned: ' || objective FROM team",
        &[&id,&input.provider,&model,&prompt,&project,&artifact,&input.room.trim(),&collaborators,&input.effort,&input.agent_runtime_skills,&input.agent]
    ).await.map_err(unavailable)?;
    Ok(Json(json!({"id":id})))
}

async fn detail(State(web): State<Web>, Path(id): Path<String>) -> Api {
    let query = format!(
        "SELECT {}, task, project, artifact, room FROM runs WHERE id=$1",
        db::RUN_FIELDS
    );
    let row = web
        .app
        .db
        .query_opt(&query, &[&id])
        .await
        .map_err(unavailable)?
        .ok_or(error(StatusCode::NOT_FOUND, "Run not found"))?;
    let agent: String = row.get(7);
    let task: Option<Value> = row.get(8);
    let project: String = row.get(9);
    let artifact: Option<Value> = row.get(10);
    let row_room: String = row.get(11);
    let mut details = db::run(row);
    details["agent"] = json!(agent);
    details["artifact"] = json!(artifact);
    details["project"] = json!(project);
    details["interactive"] = json!(task.as_ref().is_none_or(|task| matches!(
        task["worker"].as_str(),
        Some("bud" | "agent_runtime" | "codex_cli")
    )));
    details["room"] = json!(row_room);
    details["agent_runtime"] = json!(
        task.as_ref()
            .is_some_and(|task| task["worker"] == "agent_runtime")
    );
    if details["status"] == "waiting_approval" {
        details["approval"] = task.unwrap_or(Value::Null);
    }
    Ok(Json(details))
}

#[derive(Deserialize)]
struct Cursor {
    after: Option<i64>,
}

async fn events(
    State(web): State<Web>,
    Path(id): Path<String>,
    Query(query): Query<Cursor>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let exists = web
        .app
        .db
        .query_opt("SELECT 1 FROM runs WHERE id=$1", &[&id])
        .await;
    match exists {
        Ok(Some(_)) => {}
        Ok(None) => return error(StatusCode::NOT_FOUND, "Run not found").into_response(),
        Err(e) => return unavailable(e).into_response(),
    }
    let token = cookie(&headers).unwrap_or_default().to_owned();
    let mut cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .or(query.after)
        .unwrap_or(0)
        .max(0);
    let output = async_stream::stream! {
        for tick in 0..600 {
            if tick%10==0 && !matches!(session(&web.app.db,&token).await,Ok(true)) { break; }
            match db::events(&web.app.db,&id,cursor).await {
                Ok(batch) => {
                    let empty=batch.is_empty();
                    for (sequence, value) in batch {
                        cursor=sequence;
                        yield Ok::<_,Infallible>(Event::default().id(sequence.to_string()).data(value.to_string()));
                    }
                    if empty { tokio::time::sleep(Duration::from_millis(400)).await; }
                }
                Err(_) => break,
            }
        }
    };
    Sse::new(output)
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Decline,
    Cancel,
    Resume,
}
#[derive(Deserialize)]
struct DecisionRequest {
    decision: Decision,
    #[serde(default)]
    note: String,
}

async fn decide(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(input): Json<DecisionRequest>,
) -> Api {
    let db = &web.app.db;
    let changed = match input.decision {
        Decision::Approve => db::transition(
            db,
            &id,
            "waiting_approval",
            "delegated",
            "approved",
            "Coding task approved",
            None,
        )
        .await
        .map_err(unavailable)?,
        Decision::Decline => db::transition(
            db,
            &id,
            "waiting_approval",
            "cancelled",
            "cancelled",
            "Coding task declined",
            None,
        )
        .await
        .map_err(unavailable)?,
        Decision::Resume => {
            let note = input.note.trim();
            if note.len() > 2000 || note.contains('\0') {
                return Err(invalid("Resume note must fit in 2,000 bytes"));
            }
            let count=db.execute(
                "WITH changed AS (UPDATE runs SET status='delegated' WHERE id=$1 AND status='paused' AND task->>'worker' IN ('bud','agent_runtime','codex_cli') RETURNING id),
                 state AS (UPDATE native_checkpoints SET state=state || jsonb_build_object('stalls',0,'recent_actions','[]'::jsonb,
                      'activity',CASE WHEN pending THEN 'An action may have been interrupted. Inspect the project before continuing.' ELSE state->>'activity' END,
                      'resume_note',COALESCE(NULLIF($2,''),state->>'resume_note',''),
                      'verified',CASE WHEN pending THEN false ELSE COALESCE((state->>'verified')::boolean,false) END,
                      'changed',pending OR COALESCE((state->>'changed')::boolean,false)), pending=false
                      WHERE run_id IN (SELECT id FROM changed))
                 INSERT INTO events (run_id,kind,body) SELECT id,'resumed','BUD will continue from its saved progress.' FROM changed",
                &[&id,&note]
            ).await.map_err(unavailable)?;
            count == 1
        }
        Decision::Cancel => {
            let count=db.execute(
                "WITH changed AS (UPDATE runs SET status='cancelled' WHERE id=$1 AND status IN ('queued','planning','delegated','working','waiting_approval','paused','interrupting') RETURNING id)
                 INSERT INTO events (run_id,kind,body) SELECT id,'cancelled','Cancellation requested. Completed actions remain recorded.' FROM changed",
                &[&id]
            ).await.map_err(unavailable)?;
            count == 1
        }
    };
    if !changed {
        return Err(error(
            StatusCode::CONFLICT,
            "Run is no longer in a state that accepts this decision",
        ));
    }
    Ok(Json(json!({"updated":true})))
}

#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}

async fn rename_run(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(input): Json<RenameRequest>,
) -> Api {
    let name = input.name.trim();
    if name.is_empty() || name.len() > 160 || name.contains('\0') {
        return Err(invalid("Enter a session name within 160 bytes"));
    }
    let count = web
        .app
        .db
        .execute("UPDATE runs SET name=$2 WHERE id=$1", &[&id, &name])
        .await
        .map_err(unavailable)?;
    if count == 0 {
        return Err(error(StatusCode::NOT_FOUND, "Session not found"));
    }
    Ok(Json(json!({"updated":true,"name":name})))
}

async fn delete_run(State(web): State<Web>, Path(id): Path<String>) -> Api {
    let count = web.app.db
        .execute(
            "DELETE FROM runs WHERE id=$1 AND status IN ('completed','failed','cancelled','interrupted')",
            &[&id],
        )
        .await
        .map_err(unavailable)?;
    if count == 0 {
        let exists = web
            .app
            .db
            .query_opt("SELECT 1 FROM runs WHERE id=$1", &[&id])
            .await
            .map_err(unavailable)?
            .is_some();
        return Err(if exists {
            error(
                StatusCode::CONFLICT,
                "Finish, cancel, or interrupt the run before deleting its session.",
            )
        } else {
            error(StatusCode::NOT_FOUND, "Session not found")
        });
    }
    Ok(Json(json!({"deleted":true})))
}

#[derive(Deserialize)]
struct Followup {
    message: String,
}

async fn followup(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(input): Json<Followup>,
) -> Api {
    let message = input.message.trim();
    if message.is_empty() || message.len() > 24_000 || message.contains('\0') {
        return Err(invalid("Enter a follow-up within 24,000 bytes"));
    }
    let count=web.app.db.execute(
        "WITH changed AS (
            UPDATE runs SET status=CASE
                WHEN status='working' THEN 'interrupting'
                WHEN status IN ('paused','completed','failed','interrupted','cancelled') AND task->>'worker' IN ('bud','agent_runtime','codex_cli') THEN 'delegated'
                WHEN status IN ('planning','paused','completed','failed','interrupted','cancelled') THEN 'queued'
                ELSE status END
            WHERE id=$1 AND (task IS NULL OR task->>'worker' IN ('bud','agent_runtime','codex_cli'))
            RETURNING id,status
         ), reset AS (
            UPDATE native_checkpoints SET pending=false,state=state || jsonb_build_object(
                'activity',CASE WHEN pending THEN 'A tool may have been interrupted. Inspect the project before continuing.' ELSE state->>'activity' END,
                'changed',pending OR COALESCE((state->>'changed')::boolean,false))
            WHERE run_id IN (SELECT id FROM changed WHERE status='delegated')
         ) INSERT INTO events(run_id,kind,body) SELECT id,'owner',$2 FROM changed",
        &[&id,&message],
    ).await.map_err(unavailable)?;
    if count == 0 {
        return Err(error(
            StatusCode::CONFLICT,
            "Start a new BUD run to follow up on this legacy delegation",
        ));
    }
    Ok(Json(json!({"updated":true})))
}

async fn get_settings(State(web): State<Web>) -> Api {
    let app = &web.app;
    let mut providers = Vec::new();
    for preset in settings::presets(app).await.map_err(unavailable)? {
        let row=app.db.query_opt("SELECT base, encrypted_key IS NOT NULL AND encrypted_key<>'' AS saved, encrypted_key='' AS cleared FROM provider_settings WHERE id=$1", &[&preset.id]).await.map_err(unavailable)?;
        let (base, saved, cleared) = row
            .map(|row| {
                (
                    row.get::<_, String>(0),
                    row.get::<_, Option<bool>>(1).unwrap_or(false),
                    row.get::<_, Option<bool>>(2).unwrap_or(false),
                )
            })
            .unwrap_or_else(|| (preset.base.clone(), false, false));
        let has_key = saved
            || (!cleared
                && base == preset.base
                && preset
                    .key_env
                    .as_ref()
                    .is_some_and(|name| std::env::var_os(name).is_some()));
        providers.push(json!({"id":preset.id,"name":preset.name,"base":base,"has_key":has_key,"effort_format":settings::effort_format(app, &preset.id).await.map_err(unavailable)?,"wire_api":settings::wire_api(app, &preset.id).await.map_err(unavailable)?}));
    }
    let row = app
        .db
        .query_opt(
            "SELECT provider,model FROM preferences WHERE singleton",
            &[],
        )
        .await
        .map_err(unavailable)?;
    let (provider, model) = row
        .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
        .unwrap_or_default();
    let worker = settings::worker(app)
        .await
        .map_err(|e| error(StatusCode::SERVICE_UNAVAILABLE, &e))?;
    let mut agents = app
        .config
        .agents
        .iter()
        .map(|agent| json!({"kind":agent.kind,"model":agent.model}))
        .collect::<Vec<_>>();
    if app.config.codex.is_some() {
        agents.push(json!({"kind":"codex_cli","model":"Configured Codex model"}));
    }
    Ok(Json(
        json!({"providers":providers,"provider":provider,"model":model,"worker":worker,
        "origin":app.config.origin,"projects":app.config.native.is_some() || app.config.codex.is_some() || app.config.agent_runtime.is_some() || app.config.codex.is_some() || app.config.project_root.is_some(),
        "agents":agents,
        "can_save_keys":std::env::var_os("BUD_SETTINGS_KEY").is_some()}),
    ))
}
#[derive(Deserialize)]
struct Preferences {
    provider: String,
    model: String,
    worker_provider: String,
    worker_model: String,
}
async fn set_preferences(State(web): State<Web>, Json(input): Json<Preferences>) -> Api {
    let app = &web.app;
    let providers = settings::presets(app).await.map_err(unavailable)?;
    if !providers.iter().any(|item| item.id == input.provider)
        || input.model.len() > 512
        || input.worker_model.len() > 512
        || (!input.worker_provider.is_empty()
            && (input.worker_model.trim().is_empty()
                || !providers
                    .iter()
                    .any(|item| item.id == input.worker_provider)))
    {
        return Err(invalid("Select valid default and worker models"));
    }
    app.db.execute(
        "INSERT INTO preferences VALUES (true,$1,$2,$3,$4) ON CONFLICT(singleton) DO UPDATE SET
         provider=EXCLUDED.provider, model=EXCLUDED.model, worker_provider=EXCLUDED.worker_provider,worker_model=EXCLUDED.worker_model",
        &[&input.provider,&input.model.trim(),&input.worker_provider,&input.worker_model.trim()]
    ).await.map_err(unavailable)?;
    Ok(Json(json!({"saved":true})))
}
async fn save_provider(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(input): Json<settings::ProviderUpdate>,
) -> Api {
    settings::save(&web.app, &id, input)
        .await
        .map_err(|e| invalid(&e))?;
    Ok(Json(json!({"saved":true})))
}

async fn review_status(State(web): State<Web>) -> Api {
    let enabled = command_review::enabled(&web.app)
        .await
        .map_err(unavailable)?;
    let row = web.app.db.query_one(
        "SELECT (SELECT count(*) FROM command_block_rules), (SELECT count(*) FROM command_block_verdicts)", &[]
    ).await.map_err(unavailable)?;
    Ok(Json(
        json!({"enabled":enabled,"rules":row.get::<_,i64>(0),"saved":row.get::<_,i64>(1)}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetReview {
    enabled: bool,
}

async fn set_review_status(State(web): State<Web>, Json(change): Json<SetReview>) -> Api {
    web.app
        .db
        .execute(
            "UPDATE command_review_settings SET enabled=$1 WHERE singleton",
            &[&change.enabled],
        )
        .await
        .map_err(unavailable)?;
    review_status(State(web)).await
}

fn validate_room(room: &str) -> Result<(), Failure> {
    if room.len() > 80 || room.chars().any(char::is_control) {
        return Err(invalid(
            "A room name must be at most 80 bytes and contain no control characters",
        ));
    }
    Ok(())
}

async fn list_skills(State(web): State<Web>) -> Api {
    Ok(Json(json!({
        "skills": skills::list(&web.app).await.map_err(unavailable)?,
        "sources":skill_sources::list(&web.app).await.map_err(unavailable)?
    })))
}

async fn save_skill(State(web): State<Web>, Json(skill): Json<skills::Skill>) -> Api {
    validate_room(&skill.room)?;
    let name = skill.name.trim();
    let instructions = skill.instructions.trim();
    if name.is_empty()
        || name.len() > 80
        || instructions.is_empty()
        || instructions.len() > 4000
        || skill.triggers.len() > 240
        || [name, instructions, &skill.triggers]
            .iter()
            .any(|value| value.contains('\0'))
    {
        return Err(invalid(
            "Enter a skill name, instructions (up to 4,000 bytes), and optional keywords.",
        ));
    }
    let db = &web.app.db;
    if skill.id.is_empty() {
        db.execute("INSERT INTO skills (id,name,triggers,instructions,enabled,room) VALUES($1,$2,$3,$4,$5,$6)",
            &[&Uuid::new_v4().to_string(),&name,&skill.triggers.trim(),&instructions,&skill.enabled,&skill.room.trim()]).await.map_err(unavailable)?;
    } else if db
        .execute(
            "UPDATE skills SET name=$2,triggers=$3,instructions=$4,enabled=$5,room=$6 WHERE id=$1",
            &[
                &skill.id,
                &name,
                &skill.triggers.trim(),
                &instructions,
                &skill.enabled,
                &skill.room.trim(),
            ],
        )
        .await
        .map_err(unavailable)?
        == 0
    {
        return Err(error(StatusCode::NOT_FOUND, "Skill not found"));
    }
    list_skills(State(web)).await
}

async fn save_sources(State(web): State<Web>, Json(source): Json<skill_sources::Input>) -> Api {
    validate_room(&source.room)?;
    skill_sources::save(&web.app, source)
        .await
        .map_err(|e| invalid(&e))?;
    list_skills(State(web)).await
}

async fn list_agents(State(web): State<Web>) -> Api {
    Ok(Json(json!({
        "custom":agents::list(&web.app).await.map_err(unavailable)?,
        "skill_checker":skills::enabled(&web.app).await.map_err(unavailable)?,
        "use_run_model":skills::use_run_model(&web.app).await.map_err(unavailable)?,
        "command_checker":command_review::enabled(&web.app).await.map_err(unavailable)?
    })))
}

async fn save_agent(State(web): State<Web>, Json(agent): Json<agents::Agent>) -> Api {
    let name = agent.name.trim();
    let prompt = agent.prompt.trim();
    if name.is_empty()
        || prompt.is_empty()
        || name.len() > 80
        || prompt.len() > 4000
        || name.contains('\0')
        || prompt.contains('\0')
        || !matches!(agent.mode.as_str(), "always" | "on_request" | "disabled")
    {
        return Err(invalid(
            "Enter an agent name, prompt (up to 4,000 bytes), and valid activation mode",
        ));
    }
    if agent.id.is_empty() {
        web.app
            .db
            .execute(
                "INSERT INTO custom_agents (id,name,prompt,mode) VALUES($1,$2,$3,$4)",
                &[&Uuid::new_v4().to_string(), &name, &prompt, &agent.mode],
            )
            .await
            .map_err(unavailable)?;
    } else if web
        .app
        .db
        .execute(
            "UPDATE custom_agents SET name=$2,prompt=$3,mode=$4 WHERE id=$1",
            &[&agent.id, &name, &prompt, &agent.mode],
        )
        .await
        .map_err(unavailable)?
        == 0
    {
        return Err(error(StatusCode::NOT_FOUND, "Sub-agent not found"));
    }
    list_agents(State(web)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupervisorSettings {
    enabled: bool,
    use_run_model: bool,
}

async fn save_supervisor(State(web): State<Web>, Json(input): Json<SupervisorSettings>) -> Api {
    web.app
        .db
        .execute(
            "UPDATE skill_supervisor_settings SET enabled=$1,use_run_model=$2 WHERE singleton",
            &[&input.enabled, &input.use_run_model],
        )
        .await
        .map_err(unavailable)?;
    list_agents(State(web)).await
}

async fn open_terminal(
    State(web): State<Web>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, Failure> {
    if headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        != Some(web.app.config.origin.as_str())
    {
        return Err(error(StatusCode::FORBIDDEN, "Request origin rejected"));
    }
    if !crate::terminal::available(&web.app) {
        return Err(error(StatusCode::FORBIDDEN, "The VPS terminal is disabled"));
    }
    let token = cookie(&headers)
        .ok_or(error(StatusCode::UNAUTHORIZED, "Sign in to continue"))?
        .to_owned();
    let permit = web.terminals.try_acquire_owned().map_err(|_| {
        error(
            StatusCode::TOO_MANY_REQUESTS,
            "Eight terminal tabs are already open",
        )
    })?;
    Ok(upgrade
        .max_message_size(16 * 1024)
        .max_frame_size(16 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            crate::terminal::run(web.app, token, socket).await;
        }))
}

#[derive(Deserialize)]
struct ProjectPolicy {
    auto_approve: bool,
}

async fn project_policy(State(web): State<Web>) -> Api {
    let enabled = db::auto_approve(&web.app.db).await.map_err(unavailable)?;
    Ok(Json(
        json!({"auto_approve": enabled, "available": web.app.config.native.is_some()}),
    ))
}

async fn save_project_policy(State(web): State<Web>, Json(input): Json<ProjectPolicy>) -> Api {
    if input.auto_approve && web.app.config.native.is_none() {
        return Err(invalid("Enable the native worker first"));
    }
    web.app.db.execute(
        "INSERT INTO project_policy VALUES (true,$1) ON CONFLICT (singleton) DO UPDATE SET auto_approve=EXCLUDED.auto_approve",
        &[&input.auto_approve],
    ).await.map_err(unavailable)?;
    project_policy(State(web)).await
}

#[derive(Deserialize)]
struct NewProvider {
    name: String,
    base: String,
    api_key: Option<String>,
    #[serde(default)]
    effort_format: String,
}

async fn create_provider(State(web): State<Web>, Json(input): Json<NewProvider>) -> Api {
    let id = settings::create_provider(
        &web.app,
        &input.name,
        settings::ProviderUpdate {
            base: input.base,
            api_key: input.api_key,
            wire_api: None,
        },
        &input.effort_format,
    )
    .await
    .map_err(|e| invalid(&e))?;
    Ok(Json(json!({"id":id})))
}

#[derive(Deserialize)]
struct WorkspaceQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    search: String,
}

async fn recent_workspaces(State(web): State<Web>) -> Api {
    let rows = web
        .app
        .db
        .query(
            "SELECT project FROM runs WHERE project <> '' GROUP BY project
             ORDER BY max(created_at) DESC LIMIT 40",
            &[],
        )
        .await
        .map_err(unavailable)?;
    let paths = rows
        .iter()
        .filter_map(|row| {
            let path: &str = row.get(0);
            web.app.config.approved_project(path).ok().flatten()
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"workspaces": paths})))
}

async fn workspaces(State(web): State<Web>, Query(input): Query<WorkspaceQuery>) -> Api {
    let config = &web.app.config;
    let base = if input.path.trim().is_empty() {
        config
            .project_root
            .clone()
            .or_else(|| std::env::var_os("HOME").map(Into::into))
            .ok_or(invalid("Enter a VPS directory"))?
    } else {
        config
            .project(input.path.trim())
            .map_err(invalid)?
            .ok_or(invalid("Enter a VPS directory"))?
    };
    let initial = input.path.trim().is_empty();
    let base = tokio::fs::canonicalize(base)
        .await
        .map_err(|_| invalid("Directory unavailable"))?;
    let mut entries = tokio::fs::read_dir(&base)
        .await
        .map_err(|_| invalid("Cannot list this directory"))?;
    let needle = input.search.to_lowercase();
    let mut folders = Vec::new();
    for _ in 0..5000 {
        let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|_| invalid("Cannot list this directory"))?
        else {
            break;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.to_lowercase().contains(&needle) {
            continue;
        }
        let path = entry.path();
        if let Ok(Some(path)) = config.project(&path.to_string_lossy()) {
            folders.push(path);
        }
        if folders.len() == 150 {
            break;
        }
    }
    folders.sort();
    let parent = base
        .parent()
        .and_then(|path| config.project(&path.to_string_lossy()).ok().flatten());
    Ok(Json(
        json!({"path":base,"parent":parent,"folders":folders,"selectable":!initial || config.project(&base.to_string_lossy()).is_ok()}),
    ))
}

async fn inbox(State(web): State<Web>) -> Api {
    let rows = web
        .app
        .db
        .query(
            "SELECT id,run_id,kind,body,read,created_at::text FROM notifications ORDER BY read ASC, created_at DESC LIMIT 100",
            &[],
        )
        .await
        .map_err(unavailable)?;
    let notifications: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let id: i64 = row.get(0);
            json!({
                "id": id,
                "run_id": row.get::<_, Option<String>>(1),
                "kind": row.get::<_, String>(2),
                "body": row.get::<_, String>(3),
                "read": row.get::<_, bool>(4),
                "created": row.get::<_, String>(5),
            })
        })
        .collect();
    Ok(Json(json!({"notifications": notifications})))
}

async fn mark_notification_read(State(web): State<Web>, Path(id): Path<i64>) -> Api {
    let count = web
        .app
        .db
        .execute(
            "UPDATE notifications SET read=true WHERE id=$1 AND NOT read",
            &[&id],
        )
        .await
        .map_err(unavailable)?;
    if count == 0 {
        return Err(error(StatusCode::NOT_FOUND, "Notification not found"));
    }
    Ok(Json(json!({"updated":true})))
}

#[derive(Deserialize)]
struct PushSubscribe {
    endpoint: String,
    #[serde(default)]
    p256dh: String,
    #[serde(default)]
    auth: String,
}

async fn push_public_key(State(web): State<Web>) -> Api {
    let public_key = web
        .app
        .push
        .as_ref()
        .map(|push| push.public_key())
        .unwrap_or_default();
    Ok(Json(json!({"public_key": public_key})))
}

async fn push_subscribe(State(web): State<Web>, Json(input): Json<PushSubscribe>) -> Api {
    if let Some(push) = web.push.as_ref() {
        match push
            .subscribe(&input.endpoint, &input.p256dh, &input.auth)
            .await
        {
            Ok(()) => Ok(Json(json!({"saved": true}))),
            Err(message) => Err(invalid(&message)),
        }
    } else {
        Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Push is not configured",
        ))
    }
}

async fn push_unsubscribe(State(web): State<Web>, Json(input): Json<PushSubscribe>) -> Api {
    if let Some(push) = web.push.as_ref() {
        match push.unsubscribe(&input.endpoint).await {
            Ok(()) => Ok(Json(json!({"removed": true}))),
            Err(message) => Err(invalid(&message)),
        }
    } else {
        Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Push is not configured",
        ))
    }
}

async fn agent_runtime_permissions(State(web): State<Web>, Path(id): Path<String>) -> Api {
    if crate::agent_runtime::session(&web.app, &id)
        .await
        .map_err(|message| error(StatusCode::BAD_GATEWAY, &message))?
        .is_none()
    {
        return Ok(Json(json!({"data":[]})));
    }
    crate::agent_runtime::permissions(&web.app, &id)
        .await
        .map(Json)
        .map_err(|message| error(StatusCode::BAD_GATEWAY, &message))
}

#[derive(Deserialize)]
struct RuntimeReply {
    permission: String,
    decision: String,
}

async fn agent_runtime_reply(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(input): Json<RuntimeReply>,
) -> Api {
    crate::agent_runtime::reply(&web.app, &id, &input.permission, &input.decision)
        .await
        .map_err(|message| error(StatusCode::BAD_REQUEST, &message))?;
    Ok(Json(json!({"updated":true})))
}

async fn capabilities(State(web): State<Web>) -> Json<Value> {
    Json(json!({"web":web.dashboard,"tui":web.tui}))
}

#[derive(Deserialize)]
struct SkillLocation {
    project: String,
}

async fn agent_runtime_skills(State(web): State<Web>, Query(input): Query<SkillLocation>) -> Api {
    crate::agent_runtime::skills(&web.app, &input.project)
        .await
        .map(Json)
        .map_err(|message| invalid(&message))
}

#[derive(Deserialize)]
struct FileLocation {
    project: String,
    #[serde(default)]
    prefix: String,
}

async fn agent_runtime_files(State(web): State<Web>, Query(input): Query<FileLocation>) -> Api {
    crate::agent_runtime::references::list(&web.app, &input.project, &input.prefix)
        .await
        .map(Json)
        .map_err(|message| invalid(&message))
}

async fn configure_agent_runtime(State(web): State<Web>, Json(patch): Json<Value>) -> Api {
    let fields = patch
        .as_object()
        .ok_or(invalid("Enter an BUD Agent configuration object"))?;
    let valid = fields.iter().all(|(key, value)| match key.as_str() {
        "shell" => value.is_null() || value.is_string(),
        "agents" => value.as_object().is_some_and(|agents| {
            agents.values().all(|agent| {
                agent.as_object().is_some_and(|agent| {
                    agent.iter().all(|(key, value)| {
                        key == "model" && (value.is_null() || value.is_string())
                    })
                })
            })
        }),
        "experimental" => value.as_object().is_some_and(|flags| {
            flags.iter().all(|(key, value)| {
                ["mcp_apps", "env_secrets"].contains(&key.as_str())
                    && (value.is_null() || value.is_boolean())
            })
        }),
        _ => false,
    });
    if fields.is_empty() || !valid {
        return Err(invalid(
            "Use supported BUD Agent shell, agent model, or experimental settings",
        ));
    }
    crate::agent_runtime::configure(&web.app, patch)
        .await
        .map_err(|message| invalid(&message))?;
    Ok(Json(json!({"updated":true})))
}
