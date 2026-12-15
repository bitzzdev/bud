use crate::App;
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Duration};

const SLACK_ENV: &str = "BUD_SLACK_WEBHOOK_URL";

pub fn slack_enabled() -> bool {
    slack_webhook().is_some()
}

fn slack_webhook() -> Option<Url> {
    let value = std::env::var(SLACK_ENV).ok()?;
    let url = Url::parse(&value).ok()?;
    (url.scheme() == "https"
        && url.host_str() == Some("hooks.slack.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with("/services/")
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

struct Gmail {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
}

#[derive(Deserialize)]
struct Message {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Messages {
    #[serde(default)]
    messages: Vec<Message>,
    next_page_token: Option<String>,
}

impl Gmail {
    fn from_env() -> Option<Self> {
        let client_id = std::env::var("BUD_GMAIL_CLIENT_ID").ok()?;
        let client_secret = std::env::var("BUD_GMAIL_CLIENT_SECRET").ok()?;
        let refresh_token = std::env::var("BUD_GMAIL_REFRESH_TOKEN").ok()?;
        Some(Self {
            client_id,
            client_secret,
            refresh_token,
        })
    }

    async fn poll(&self, app: &App, slack: bool) -> Result<(), &'static str> {
        let mut token_url =
            Url::parse("https://oauth2.googleapis.com/token").map_err(|_| "Invalid OAuth URL")?;
        token_url.query_pairs_mut().extend_pairs([
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("refresh_token", self.refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ]);
        let form = token_url.query().unwrap_or_default().to_owned();
        token_url.set_query(None);
        let response = app
            .http
            .post(token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| "Gmail OAuth connection failed")?;
        let token = response
            .error_for_status()
            .map_err(|_| "Gmail OAuth refresh rejected; check the read-only grant")?
            .json::<AccessToken>()
            .await
            .map_err(|_| "Invalid Gmail token response")?;
        let mut cursor = None::<String>;
        for _ in 0..10 {
            let mut query = vec![
                ("labelIds", "INBOX"),
                ("labelIds", "UNREAD"),
                ("maxResults", "100"),
                ("fields", "messages(id),nextPageToken"),
            ];
            if let Some(page) = cursor.as_deref() {
                query.push(("pageToken", page));
            }
            let page = app
                .http
                .get("https://gmail.googleapis.com/gmail/v1/users/me/messages")
                .bearer_auth(&token.access_token)
                .query(&query)
                .timeout(Duration::from_secs(15))
                .send()
                .await
                .map_err(|_| "Gmail search connection failed")?
                .error_for_status()
                .map_err(|_| "Gmail search rejected; check the read-only grant")?
                .json::<Messages>()
                .await
                .map_err(|_| "Invalid Gmail search response")?;
            let ids = page
                .messages
                .into_iter()
                .map(|message| message.id)
                .collect::<Vec<_>>();
            app.db
                .execute(
                    "WITH discovered AS (
                        INSERT INTO gmail_seen(id) SELECT unnest($1::text[])
                        ON CONFLICT DO NOTHING RETURNING id
                     ) INSERT INTO notifications(run_id,kind,body,slack_pending)
                       SELECT NULL,'gmail_unread',count(*) || ' unread Gmail message(s).', $2
                       FROM discovered HAVING count(*) > 0",
                    &[&ids, &slack],
                )
                .await
                .map_err(|_| "Could not save Gmail notification")?;
            cursor = page.next_page_token;
            if cursor.is_none() {
                break;
            }
        }
        Ok(())
    }
}

fn slack_text(kind: &str) -> &'static str {
    match kind {
        "gmail_unread" => "BUD found unread Gmail messages. Open the BUD Inbox.",
        "test_failed" => "A BUD coding run failed verification. Open the BUD Inbox.",
        "work_finished" => "A BUD coding run finished. Open the BUD Inbox.",
        "needs_approval" => "A BUD coding run needs your attention. Open the BUD Inbox.",
        _ => "BUD has a new notification. Open the BUD Inbox.",
    }
}

async fn send_pending(app: &App, webhook: &Url) -> Result<(), &'static str> {
    let rows = app
        .db
        .query(
            "SELECT id,kind FROM notifications WHERE slack_pending ORDER BY id LIMIT 20",
            &[],
        )
        .await
        .map_err(|_| "Could not read pending Slack notifications")?;
    for row in rows {
        let id: i64 = row.get(0);
        let kind: String = row.get(1);
        let response = app
            .http
            .post(webhook.clone())
            .timeout(Duration::from_secs(10))
            .json(&json!({"text": slack_text(&kind)}))
            .send()
            .await
            .map_err(|_| "Slack connection failed")?;
        if response.status() != StatusCode::OK {
            return Err("Slack rejected a notification; it remains queued");
        }
        app.db
            .execute(
                "UPDATE notifications SET slack_pending=false WHERE id=$1",
                &[&id],
            )
            .await
            .map_err(|_| "Could not record Slack delivery")?;
    }
    Ok(())
}

pub async fn watch(app: Arc<App>) {
    let gmail = Gmail::from_env();
    let slack = slack_webhook();
    if gmail.is_none() && slack.is_none() {
        return;
    }
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Some(gmail) = &gmail
            && let Err(error) = gmail.poll(&app, slack.is_some()).await
        {
            eprintln!("BUD: {error}");
        }
        if let Some(webhook) = &slack
            && let Err(error) = send_pending(&app, webhook).await
        {
            eprintln!("BUD: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::slack_text;

    #[test]
    fn slack_payloads_are_generic() {
        assert_eq!(
            slack_text("gmail_unread"),
            "BUD found unread Gmail messages. Open the BUD Inbox."
        );
        assert_eq!(
            slack_text("user-supplied-body"),
            "BUD has a new notification. Open the BUD Inbox."
        );
    }
}
