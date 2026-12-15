use crate::{App, config::Provider, db};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) async fn response(
    client: &Client,
    provider: &Provider,
    operation: &str,
    body: Option<Value>,
) -> Result<reqwest::Response, String> {
    let method = if body.is_some() {
        Method::POST
    } else {
        Method::GET
    };
    let mut request = client.request(method, provider.endpoint(operation)?);
    let key = provider.api_key.clone().or_else(|| {
        provider
            .key_env
            .as_ref()
            .and_then(|name| std::env::var(name).ok())
    });
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Provider request failed")?;
    if !response.status().is_success() {
        return Err(format!(
            "Provider returned HTTP {}",
            response.status().as_u16()
        ));
    }
    Ok(response)
}

pub async fn send(
    client: &Client,
    provider: &Provider,
    operation: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    read_json(response(client, provider, operation, body).await?).await
}

async fn read_json(mut response: reqwest::Response) -> Result<Value, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Provider response could not be read")?
    {
        if chunk.len() > (12 * 1024 * 1024usize).saturating_sub(bytes.len()) {
            return Err("Provider response exceeded size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "Provider returned invalid JSON".into())
}

pub async fn models(client: &Client, provider: &Provider) -> Result<Value, String> {
    let source = send(client, provider, "models", None).await?;
    let models: Vec<_> = source["data"]
        .as_array()
        .ok_or("Provider has no model catalog")?
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            let zero = |name: &str| {
                let price = &m["pricing"][name];
                price.as_f64().or_else(|| price.as_str()?.parse().ok()) == Some(0.0)
            };
            Some(json!({
                "id":id, "name":m["name"].as_str().unwrap_or(id),
                "free":id.ends_with(":free") || (zero("prompt") && zero("completion")),
                "tools":m["supported_parameters"].as_array().map(|a| a.iter().any(|p|p=="tools"))
            }))
        })
        .collect();
    Ok(json!({"models":models}))
}

pub async fn completion(
    client: &Client,
    provider: &Provider,
    body: Value,
) -> Result<Value, String> {
    let response = send(client, provider, "chat/completions", Some(body)).await?;
    let message = response["choices"][0]["message"].clone();
    if !message.is_object() {
        return Err("Provider returned no assistant message".into());
    }
    Ok(message)
}

pub async fn live_completion(
    app: &App,
    id: &str,
    status: &str,
    provider: &Provider,
    mut body: Value,
) -> Result<Value, String> {
    body["stream"] = json!(true);
    let effort: String = app
        .db
        .query_one("SELECT effort FROM runs WHERE id=$1", &[&id])
        .await
        .map_err(|_| "Could not load reasoning effort")?
        .get(0);
    if !effort.is_empty() {
        match crate::settings::effort_format(app, &provider.id)
            .await
            .map_err(|_| "Could not load provider reasoning settings")?
            .as_str()
        {
            "router" => body["reasoning"] = json!({"effort":effort}),
            "standard" => body["reasoning_effort"] = json!(effort),
            "thinking" => body["chat_template_kwargs"] = json!({"enable_thinking":true}),
            _ => {}
        }
    }
    let mut response = response(&app.http, provider, "chat/completions", Some(body)).await?;
    if !response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
    {
        let message = read_json(response).await?["choices"][0]["message"].clone();
        return message
            .is_object()
            .then_some(message)
            .ok_or("Provider returned no assistant message".into());
    }
    db::event(&app.db, id, "response_start", "")
        .await
        .map_err(|_| "Could not record response start")?;
    let mut pending = Vec::new();
    let mut data = String::new();
    let mut content = String::new();
    let mut calls = BTreeMap::<u64, (String, String, String)>::new();
    let mut received = 0;
    let mut complete = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Model response stream interrupted")?
    {
        received += chunk.len();
        if received > 12 * 1024 * 1024 {
            return Err("Provider response exceeded size limit".into());
        }
        pending.extend_from_slice(&chunk);
        let before = content.len();
        let mut consumed = 0;
        for line in pending.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            consumed += line.len();
            let line = std::str::from_utf8(line).map_err(|_| "Invalid response text")?;
            if let Some(value) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(value.strip_prefix(' ').unwrap_or(value));
                continue;
            }
            if !line.trim().is_empty() || data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                complete = true;
                break;
            }
            let frame: Value =
                serde_json::from_str(&data).map_err(|_| "Invalid model response event")?;
            data.clear();
            if frame["error"].is_object() {
                return Err("Provider returned a streaming error".into());
            }
            let choice = &frame["choices"][0];
            complete |= choice["finish_reason"].is_string();
            let delta = &choice["delta"];
            if let Some(text) = delta["content"].as_str() {
                content.extend(text.chars().filter(|&value| value != '\0'));
            }
            if let Some(parts) = delta["tool_calls"].as_array() {
                for part in parts {
                    let key = part["index"]
                        .as_u64()
                        .ok_or("Missing streamed tool index")?;
                    let call = calls.entry(key).or_default();
                    call.0.push_str(part["id"].as_str().unwrap_or_default());
                    call.1
                        .push_str(part["function"]["name"].as_str().unwrap_or_default());
                    call.2
                        .push_str(part["function"]["arguments"].as_str().unwrap_or_default());
                }
            }
        }
        pending.drain(..consumed);
        if before != content.len() {
            let saved = app.db.execute(
                "INSERT INTO events(run_id,kind,body) SELECT id,'response_delta',$3 FROM runs WHERE id=$1 AND status=$2",
                &[&id, &status, &&content[before..]],
            ).await.map_err(|_| "Could not record response text")?;
            if saved == 0 {
                return Err("Run is no longer active".into());
            }
        }
        if complete {
            break;
        }
    }
    if !complete {
        return Err("Model response stream ended before completion".into());
    }
    let tool_calls: Vec<_> = calls.into_values().map(|(id, name, arguments)| {
        json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments}})
    }).collect();
    Ok(json!({"content":content,"tool_calls":tool_calls}))
}
