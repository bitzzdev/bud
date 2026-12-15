use crate::{
    App,
    config::{KILO_GATEWAY_BASE, KILO_LEGACY_BASE, Provider, provider_base},
};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, AeadCore, OsRng, Payload},
};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct ProviderUpdate {
    pub base: String,
    pub api_key: Option<String>,
    pub wire_api: Option<String>,
}

fn cipher() -> Result<Aes256Gcm, String> {
    let value = std::env::var("BUD_SETTINGS_KEY")
        .map_err(|_| "Add BUD_SETTINGS_KEY on the VPS to save API keys")?;
    let bytes = hex::decode(value.trim())
        .map_err(|_| "BUD_SETTINGS_KEY must contain 64 hexadecimal characters")?;
    Aes256Gcm::new_from_slice(&bytes)
        .map_err(|_| "BUD_SETTINGS_KEY must contain 64 hexadecimal characters".into())
}

pub async fn migrate_kilo_gateway(
    db: &tokio_postgres::Client,
) -> Result<(), tokio_postgres::Error> {
    db.execute(
        "UPDATE provider_settings SET base=$1 WHERE id='kilo' AND rtrim(base,'/')=$2",
        &[&KILO_GATEWAY_BASE, &KILO_LEGACY_BASE],
    )
    .await?;
    Ok(())
}

pub async fn resolve(app: &App, id: &str) -> Result<Provider, String> {
    let mut provider = preset(app, id).await?;
    if let Some(row) = app
        .db
        .query_opt(
            "SELECT base,encrypted_key FROM provider_settings WHERE id=$1",
            &[&id],
        )
        .await
        .map_err(|_| "Could not read provider settings")?
    {
        let stored_base: String = row.get(0);
        let base = provider_base(id, &stored_base).to_owned();
        let saved: Option<String> = row.get(1);
        if base != provider.base {
            provider.key_env = None;
        }
        provider.base = base;
        if let Some(secret) = saved {
            if secret.is_empty() {
                provider.key_env = None;
            } else {
                let bytes = hex::decode(secret).map_err(|_| "Invalid stored provider key")?;
                if bytes.len() < 12 {
                    return Err("Invalid stored provider key".into());
                }
                let (nonce, encrypted) = bytes.split_at(12);
                let data = cipher()?
                    .decrypt(
                        nonce.into(),
                        Payload {
                            msg: encrypted,
                            aad: id.as_bytes(),
                        },
                    )
                    .map_err(|_| "Could not decrypt provider key")?;
                provider.api_key =
                    Some(String::from_utf8(data).map_err(|_| "Invalid stored provider key")?);
            }
        }
    }
    Ok(provider)
}

pub async fn save(app: &App, id: &str, update: ProviderUpdate) -> Result<(), String> {
    let mut provider = preset(app, id).await?;
    provider.base = provider_base(id, update.base.trim().trim_end_matches('/')).to_owned();
    provider.endpoint("models")?;
    let encrypted = encrypted_key(id, update.api_key)?;
    if update
        .wire_api
        .as_deref()
        .is_some_and(|mode| !["auto", "chat", "responses"].contains(&mode))
    {
        return Err("Choose Automatic, Chat Completions, or Responses".into());
    }
    app.db.execute(
        "INSERT INTO provider_settings (id,base,encrypted_key,wire_api) VALUES ($1,$2,$3,COALESCE($4,'auto'))
         ON CONFLICT(id) DO UPDATE SET base=EXCLUDED.base,
         wire_api=COALESCE($4,provider_settings.wire_api), encrypted_key=CASE
         WHEN EXCLUDED.encrypted_key IS NOT NULL THEN EXCLUDED.encrypted_key
         WHEN provider_settings.base<>EXCLUDED.base THEN '' ELSE provider_settings.encrypted_key END",
         &[&id,&provider.base,&encrypted,&update.wire_api]
    ).await.map_err(|_| "Could not save provider settings")?;
    Ok(())
}

pub async fn wire_api(app: &App, id: &str) -> Result<String, tokio_postgres::Error> {
    let row = app
        .db
        .query_opt("SELECT wire_api FROM provider_settings WHERE id=$1", &[&id])
        .await?;
    Ok(row.map(|row| row.get(0)).unwrap_or_else(|| "auto".into()))
}

pub async fn worker(app: &App) -> Result<Option<(String, String)>, String> {
    let row = app
        .db
        .query_opt(
            "SELECT worker_provider,worker_model FROM preferences WHERE singleton",
            &[],
        )
        .await
        .map_err(|_| "Could not read worker settings")?;
    if let Some(row) = row {
        let id: String = row.get(0);
        let model: String = row.get(1);
        return Ok((!id.is_empty()).then_some((id, model)));
    }
    Ok(app
        .config
        .openai_worker
        .as_ref()
        .map(|worker| (worker.provider.clone(), worker.model.clone())))
}

pub async fn presets(app: &App) -> Result<Vec<Provider>, tokio_postgres::Error> {
    let mut providers = app.config.providers.clone();
    for (id, name, base, key) in [
        (
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
        ),
        (
            "nvidia",
            "NVIDIA NIM",
            "https://integrate.api.nvidia.com/v1",
            "NVIDIA_API_KEY",
        ),
        (
            "groq",
            "Groq",
            "https://api.groq.com/openai/v1",
            "GROQ_API_KEY",
        ),
        (
            "cerebras",
            "Cerebras",
            "https://api.cerebras.ai/v1",
            "CEREBRAS_API_KEY",
        ),
    ] {
        if !providers.iter().any(|provider| provider.id == id) {
            providers.push(Provider {
                id: id.into(),
                name: name.into(),
                base: base.into(),
                key_env: Some(key.into()),
                api_key: None,
            });
        }
    }
    for row in app.db.query(
        "SELECT p.id,c.name,p.base FROM custom_providers c JOIN provider_settings p USING(id) ORDER BY lower(c.name),c.id", &[]
    ).await? {
        providers.push(Provider {id:row.get(0),name:row.get(1),base:row.get(2),key_env:None,api_key:None});
    }
    Ok(providers)
}

async fn preset(app: &App, id: &str) -> Result<Provider, String> {
    presets(app)
        .await
        .map_err(|_| "Could not load providers")?
        .into_iter()
        .find(|item| item.id == id)
        .ok_or("Unknown provider".into())
}

pub async fn create_provider(
    app: &App,
    name: &str,
    update: ProviderUpdate,
    format: &str,
) -> Result<String, String> {
    if name.trim().is_empty()
        || name.len() > 120
        || name.contains('\0')
        || !["", "standard", "router", "thinking"].contains(&format)
    {
        return Err("Enter a provider name and a supported reasoning format".into());
    }
    let id = format!("custom-{}", uuid::Uuid::new_v4());
    let provider = Provider {
        id: id.clone(),
        name: name.trim().into(),
        base: update.base.trim().trim_end_matches('/').into(),
        key_env: None,
        api_key: None,
    };
    provider.endpoint("models")?;
    let encrypted = encrypted_key(&id, update.api_key)?;
    app.db.execute(
        "WITH config AS (INSERT INTO provider_settings(id,base,encrypted_key) VALUES ($1,$2,$3) RETURNING id)
         INSERT INTO custom_providers(id,name,effort_format) SELECT id,$4,$5 FROM config",
        &[&id,&provider.base,&encrypted,&provider.name,&format],
    ).await.map_err(|_| "Could not create provider")?;
    Ok(id)
}

pub async fn effort_format(app: &App, id: &str) -> Result<String, tokio_postgres::Error> {
    Ok(match id {
        "openrouter" | "kilo" => "router".into(),
        "openai" | "groq" | "cerebras" => "standard".into(),
        "nvidia" => "thinking".into(),
        _ => app
            .db
            .query_opt(
                "SELECT effort_format FROM custom_providers WHERE id=$1",
                &[&id],
            )
            .await?
            .map(|row| row.get(0))
            .unwrap_or_default(),
    })
}

fn encrypted_key(id: &str, value: Option<String>) -> Result<Option<String>, String> {
    Ok(match value.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(String::new()),
        Some(key) if key.len() <= 4096 && key.bytes().all(|b| b.is_ascii_graphic()) => {
            let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
            let output = cipher()?
                .encrypt(
                    &nonce,
                    Payload {
                        msg: key.as_bytes(),
                        aad: id.as_bytes(),
                    },
                )
                .map_err(|_| "Could not encrypt provider key")?;
            Some(hex::encode([nonce.as_slice(), output.as_slice()].concat()))
        }
        _ => return Err("Invalid API key".into()),
    })
}
