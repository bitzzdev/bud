use crate::{App, provider, settings};
use axum::{
    Json,
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

const PREFIX: &str = "/api/runtime/provider/";

fn bridge_key(provider: &str, model: &str) -> Result<String, String> {
    let password = super::password().map_err(|_| "BUD Agent authentication is unavailable")?;
    Ok(format!(
        "{:x}",
        Sha256::digest(format!("bud-provider-v1\0{provider}\0{model}\0{password}"))
    ))
}

pub(super) async fn resolve(
    app: &App,
    directory: &Path,
    provider_id: &str,
    model: &str,
    effort: &str,
) -> Result<(Value, bool), String> {
    let mut selected = json!({"providerID": provider_id, "id": model});
    if !effort.is_empty() {
        selected["variant"] = json!(effort);
    }
    let documents = super::config_documents(app, directory).await?;
    let configured = |id: &str| {
        documents.iter().rev().find_map(|document| {
            document["info"]["providers"][id]["models"][model]
                .as_object()
                .map(|_| &document["info"]["providers"][id]["models"][model])
        })
    };
    if configured(provider_id).is_some() {
        return Ok((selected, false));
    }

    let wire_api = settings::wire_api(app, provider_id)
        .await
        .map_err(|_| "Could not read provider API format")?;
    let token = bridge_key(provider_id, model)?;
    let digest = Sha256::digest(format!("{provider_id}\0{model}\0{wire_api}\0{token}"));
    let managed = format!("bud-{}", hex::encode(&digest[..12]));
    if configured(&managed).is_some() {
        return Ok((json!({"providerID": managed, "id": model}), true));
    }

    let provider = settings::resolve(app, provider_id).await?;
    let catalog = provider::send(&app.http, &provider, "models", None).await;
    let Some(entry) = catalog
        .as_ref()
        .ok()
        .and_then(|catalog| catalog["data"].as_array())
        .and_then(|rows| rows.iter().find(|entry| entry["id"] == model))
    else {
        return Ok((selected, false));
    };
    let mut metadata = json!({"name": entry["name"].as_str().unwrap_or(model)});
    if let Some(parameters) = entry["supported_parameters"].as_array() {
        metadata["capabilities"] = json!({"tools": parameters.iter().any(|p| p == "tools")});
    } else {
        metadata["capabilities"] = json!({"tools": true});
    }
    if let Some(context) = entry["context_length"].as_u64().filter(|n| *n > 0) {
        metadata["limit"]["context"] = json!(context);
    }
    if let Some(output) = entry["top_provider"]["max_completion_tokens"]
        .as_u64()
        .or_else(|| entry["max_output_tokens"].as_u64())
        .filter(|n| *n > 0)
    {
        metadata["limit"]["output"] = json!(output);
    }
    let catalog_responses = entry["supported_endpoints"]
        .as_array()
        .is_some_and(|endpoints| {
            endpoints
                .iter()
                .any(|value| matches!(value.as_str(), Some("responses" | "/v1/responses")))
                && !endpoints.iter().any(|value| {
                    matches!(
                        value.as_str(),
                        Some("chat/completions" | "/v1/chat/completions")
                    )
                })
        });
    let package = if wire_api == "responses" || (wire_api == "auto" && catalog_responses) {
        "@opencode/ai/providers/openai"
    } else {
        "@opencode/ai/providers/openai-compatible"
    };
    let base = format!("http://{}{PREFIX}{provider_id}", app.config.bind);

    super::configure(
        app,
        json!({"providers": {
            (managed.clone()): {
                "name": provider.name,
                "package": package,
                "settings": {"baseURL": base, "apiKey": token},
                "models": {(model): metadata}
            }
        }}),
    )
    .await?;
    Ok((json!({"providerID": managed, "id": model}), true))
}

pub(crate) async fn forward(
    app: &App,
    provider_id: &str,
    operation: &str,
    headers: &HeaderMap,
    body: Value,
) -> Response {
    let Some(model) = body["model"].as_str() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(key) = bridge_key(provider_id, model) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    let matches = presented.len() == key.len()
        && presented
            .bytes()
            .zip(key.bytes())
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0;
    if !matches || headers.contains_key(header::ORIGIN) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let Ok(provider) = settings::resolve(app, provider_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut upstream = match provider::response(&app.http, &provider, operation, Some(body)).await {
        Ok(response) => response,
        Err(message) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": {"message": message}})),
            )
                .into_response();
        }
    };
    let status = upstream.status();
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or(axum::http::HeaderValue::from_static("application/json"));
    let stream = async_stream::stream! {
        while let Some(chunk) = upstream.chunk().await.transpose() {
            let failed = chunk.is_err();
            yield chunk;
            if failed {
                break;
            }
        }
    };
    (
        status,
        [(header::CONTENT_TYPE, content_type)],
        Body::from_stream(stream),
    )
        .into_response()
}
