mod agent_adapter;
mod agent_runtime;
mod agents;
mod artifact;
mod checkpoint;
mod codex_cli;
mod command_review;
mod config;
mod db;
mod mailbox;
mod native;
mod provider;
mod push;
mod settings;
mod skill_sources;
mod skills;
mod terminal;
mod web;
mod worker;

use config::Config;
use std::{sync::Arc, time::Duration};

struct App {
    config: Config,
    db: tokio_postgres::Client,
    http: reqwest::Client,
    push: Option<push::Push>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let role = args.next().unwrap_or_else(|| "web".into());
    if role == "hash-password" {
        return web::hash_password();
    }
    let config = Config::load()?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(100))
        .build()?;
    if role == "tui" {
        let options: serde_json::Value = http
            .get(format!("{}/capabilities", config.origin))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if options["tui"] != true {
            return Err("Start BUD with server --tui to enable terminal attachment".into());
        }
        let backend = config
            .agent_runtime
            .as_ref()
            .ok_or("Configure the BUD Agent backend first")?;
        let status = tokio::process::Command::new(
            std::env::var_os("BUD_AGENT_BIN").unwrap_or_else(|| "bud-agent".into()),
        )
        .arg("--server")
        .arg(&backend.url)
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| {
            ["PATH", "HOME", "TERM", "COLORTERM", "LANG", "SHELL"]
                .iter()
                .any(|value| name == *value)
        }))
        .env("OPENCODE_PASSWORD", agent_runtime::password()?)
        .status()
        .await?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("BUD Agent terminal exited with {status}").into())
        };
    }
    if role == "web" && config.agent_runtime.is_some() {
        let response = http.get(&config.origin).send().await?;
        if !response.status().is_success() {
            return Err("Start BUD with server --web before opening the dashboard".into());
        }
        println!("BUD dashboard: {}", config.origin);
        return Ok(());
    }
    let db = db::connect().await?;
    let push = push::Push::new(http.clone()).await.ok();
    let app = Arc::new(App {
        config,
        db,
        http,
        push,
    });
    match role.as_str() {
        "web" => web::serve(app, true, false).await,
        "server" => {
            let mut dashboard = false;
            let mut tui = false;
            for flag in args {
                match flag.as_str() {
                    "--web" => dashboard = true,
                    "--tui" => tui = true,
                    _ => return Err(format!("Unknown server option: {flag}").into()),
                }
            }
            agent_runtime::ready(&app).await?;
            web::initialize(&app).await?;
            tokio::select! {
                result=web::serve(app.clone(),dashboard,tui)=>result,
                result=worker::serve(app)=>result,
                result=shutdown()=>result.map_err(Into::into),
            }
        }
        "worker" => tokio::select! {
            result = worker::serve(app) => result,
            result = shutdown() => result.map_err(Into::into),
        },
        _ => Err("Expected server, web, tui, worker, or hash-password".into()),
    }
}

#[cfg(unix)]
async fn shutdown() -> std::io::Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

impl App {
    pub async fn notify(&self, run_id: &str, kind: &str, body: &str) -> Result<(), String> {
        db::notification(&self.db, run_id, kind, body)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(push) = &self.push {
            let _ = push.send(run_id, kind, body).await;
        }
        Ok(())
    }
}
