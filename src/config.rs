use serde::Deserialize;
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

pub const KILO_LEGACY_BASE: &str = "https://api.kilo.ai/api/openrouter";
pub const KILO_GATEWAY_BASE: &str = "https://ai-gateway.kilo.ai/api/v1";

pub fn provider_base<'a>(id: &str, base: &'a str) -> &'a str {
    if id == "kilo" && base.trim_end_matches('/') == KILO_LEGACY_BASE {
        KILO_GATEWAY_BASE
    } else {
        base
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub origin: String,
    pub bind: String,
    pub owner_email: String,
    pub workspace_root: PathBuf,
    pub project_root: Option<PathBuf>,
    #[serde(default = "default_main_agents")]
    pub max_main_agents: usize,
    pub providers: Vec<Provider>,
    #[serde(default)]
    pub agents: Vec<Agent>,
    pub verify: Option<Verify>,
    pub openai_worker: Option<ApiWorker>,
    pub codex: Option<Codex>,
    pub terminal_shell: Option<PathBuf>,
    pub native: Option<Native>,
    #[serde(alias = "opencode")]
    pub agent_runtime: Option<crate::agent_runtime::Config>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base: String,
    pub key_env: Option<String>,
    #[serde(skip)]
    pub api_key: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub kind: String,
    pub base: String,
    #[serde(default)]
    pub key_env: Option<String>,
    pub model: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verify {
    pub command: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiWorker {
    pub provider: String,
    pub model: String,
}

#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Codex {
    pub binary: PathBuf,
    pub bubblewrap: PathBuf,
    pub codex_home: PathBuf,
    pub path: String,
    #[serde(default)]
    pub desktop: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Native {
    pub bubblewrap: PathBuf,
    #[serde(default)]
    pub checks: std::collections::BTreeMap<String, Vec<String>>,
}

fn default_main_agents() -> usize {
    4
}

impl Config {
    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let file = std::env::var("DESK_CONFIG").unwrap_or_else(|_| "desk.toml".into());
        let mut config: Self = toml::from_str(&std::fs::read_to_string(file)?)?;
        if !(1..=32).contains(&config.max_main_agents) {
            return Err("max_main_agents must be between 1 and 32".into());
        }
        if let Some(backend) = &mut config.agent_runtime {
            backend.allow_selected_projects |=
                std::env::var("BUD_AGENT_SELECTED_PROJECTS").as_deref() == Ok("1");
            backend.validate()?;
        }
        let origin = reqwest::Url::parse(&config.origin)?;
        let local = config.local();
        if origin.origin().ascii_serialization() != config.origin
            || !(origin.scheme() == "https" || local)
            || !config
                .bind
                .parse::<std::net::SocketAddr>()?
                .ip()
                .is_loopback()
            || !config.workspace_root.is_absolute()
            || config
                .project_root
                .as_ref()
                .is_some_and(|p| !p.is_absolute())
            || config.owner_email.trim().is_empty()
            || config
                .terminal_shell
                .as_ref()
                .is_some_and(|p| !p.is_absolute())
            || config.providers.is_empty()
        {
            return Err("Invalid origin, loopback bind, workspace root, owner or providers".into());
        }
        let mut ids = HashSet::new();
        for provider in &mut config.providers {
            provider.base = provider_base(&provider.id, &provider.base).to_owned();
            if provider.id.is_empty() || !ids.insert(&provider.id) {
                return Err("Provider IDs must be nonempty and unique".into());
            }
            provider.endpoint("models")?;
        }
        for agent in &config.agents {
            if agent.kind.trim().is_empty()
                || agent.model.trim().is_empty()
                || !["codex_app_server", "open_code_server"].contains(&agent.kind.trim())
            {
                return Err("Each agent needs a supported kind and a model".into());
            }
            let _ = reqwest::Url::parse(&agent.base).map_err(|_| "Invalid agent base URL")?;
        }

        if let Some(verify) = &config.verify
            && (verify.command.is_empty() || verify.command.iter().any(|part| part.is_empty()))
        {
            return Err("Verification command must be non-empty".into());
        }

        if let Some(worker) = &config.openai_worker
            && (config.provider(&worker.provider).is_none() || worker.model.trim().is_empty())
        {
            return Err("OpenAI worker requires a configured provider and model".into());
        }
        if let Some(codex) = &config.codex
            && ![&codex.binary, &codex.bubblewrap, &codex.codex_home]
                .iter()
                .all(|p| p.is_absolute())
        {
            return Err("Codex paths must be absolute".into());
        }
        if let Some(native) = &config.native
            && (!native.bubblewrap.is_absolute()
                || native.checks.iter().any(|(name, args)| {
                    name.is_empty()
                        || name.len() > 80
                        || args.is_empty()
                        || !args[0].starts_with("/usr/")
                }))
        {
            return Err(
                "Native checks need a name and an absolute executable path under /usr".into(),
            );
        }
        Ok(config)
    }

    pub fn project(&self, selection: &str) -> Result<Option<PathBuf>, &'static str> {
        if selection.is_empty() {
            return Ok(None);
        }
        let path = Path::new(selection);
        if selection.len() > 512
            || selection.chars().any(char::is_control)
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err("Enter a project path without parent traversal");
        }
        let root;
        let (candidate, relative_root) = if path.is_absolute() {
            (path.to_owned(), None)
        } else if let Some(path) = selection.strip_prefix("~/") {
            let home =
                std::env::var_os("HOME").ok_or("The VPS home directory is not configured")?;
            (PathBuf::from(home).join(path.trim_start_matches('/')), None)
        } else {
            root = self
                .project_root
                .as_ref()
                .ok_or("Enter an absolute VPS project path")?
                .canonicalize()
                .map_err(|_| "Configured project root is unavailable")?;
            (root.join(path), Some(&root))
        };
        let directory = candidate
            .canonicalize()
            .map_err(|_| "Project directory is unavailable to BUD on the VPS")?;
        if !directory.is_dir() {
            return Err("Enter a project directory, not a file");
        }
        if let Some(root) = relative_root
            && (directory == *root || !directory.starts_with(root))
        {
            return Err(
                "Relative paths must stay inside the configured project root. Use an absolute path for another project.",
            );
        }
        if directory
            .to_str()
            .is_none_or(|path| path.len() > 512 || path.chars().any(char::is_control))
        {
            return Err("The resolved project path must be valid UTF-8 and at most 512 bytes");
        }
        self.check_project_boundary(&directory)?;
        Ok(Some(directory))
    }

    pub fn approved_project(&self, selection: &str) -> Result<Option<PathBuf>, &'static str> {
        let directory = self.project(selection)?;
        // New runs save the canonical path shown on the approval screen.
        if Path::new(selection).is_absolute() && directory.as_deref() != Some(Path::new(selection))
        {
            return Err(
                "The approved project path changed. Create a new run to approve its new location.",
            );
        }
        Ok(directory)
    }

    fn check_project_boundary(&self, directory: &Path) -> Result<(), &'static str> {
        let system = [
            "/boot", "/dev", "/etc", "/proc", "/root", "/run", "/sys", "/usr",
        ];
        let overlaps = |path: &Path| directory.starts_with(path) || path.starts_with(directory);
        if system.iter().any(|path| overlaps(Path::new(path)))
            || matches!(directory.to_str(), Some("/home" | "/var"))
            || directory.components().any(|part| {
                matches!(part, Component::Normal(name)
                if name == ".ssh" || name == ".gnupg" || name == ".aws" || name == ".kube")
            })
        {
            return Err("Choose a project folder outside system and credential directories");
        }
        if std::env::var_os("HOME")
            .and_then(|home| PathBuf::from(home).canonicalize().ok())
            .is_some_and(|home| home.starts_with(directory))
        {
            return Err("Choose a project folder inside the home directory");
        }
        let workspace = self
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| self.workspace_root.clone());
        if overlaps(&workspace) {
            return Err("Choose a project folder separate from BUD's run workspaces");
        }
        let config =
            PathBuf::from(std::env::var_os("DESK_CONFIG").unwrap_or_else(|| "desk.toml".into()));
        if let Ok(config) = config.canonicalize()
            && let Some(parent) = config.parent()
            && (overlaps(&config)
                || ["runtime.env", "pgdata", "pgsocket"]
                    .iter()
                    .any(|name| overlaps(&parent.join(name))))
        {
            return Err("Choose a project folder separate from BUD's configuration and database");
        }
        Ok(())
    }

    pub fn local(&self) -> bool {
        self.origin.starts_with("http://127.0.0.1:")
    }

    pub fn provider(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }
}

impl Provider {
    pub fn endpoint(&self, suffix: &str) -> Result<reqwest::Url, &'static str> {
        let mut url = reqwest::Url::parse(&self.base).map_err(|_| "Invalid provider URL")?;
        let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
        if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query().is_some()
        {
            return Err("Provider URL must use HTTPS or loopback HTTP");
        }
        url.set_path(&format!("{}/{}", url.path().trim_end_matches('/'), suffix));
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_only_the_builtin_legacy_kilo_url() {
        assert_eq!(provider_base("kilo", KILO_LEGACY_BASE), KILO_GATEWAY_BASE);
        assert_eq!(
            provider_base("kilo", &format!("{KILO_LEGACY_BASE}/")),
            KILO_GATEWAY_BASE
        );
        assert_eq!(provider_base("other", KILO_LEGACY_BASE), KILO_LEGACY_BASE);
        assert_eq!(
            provider_base("kilo", "https://custom.example/v1"),
            "https://custom.example/v1"
        );
    }
}
