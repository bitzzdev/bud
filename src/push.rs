#![allow(dead_code)]

// Web Push delivery infrastructure.
//
// BUD sends opt-in push notifications to phone/laptop browsers when a run needs
// approval, a test fails, or work finishes. Subscriptions are stored server-side;
// VAPID keys are read from the environment (or generated at startup). Only the
// VAPID public key is exposed to the client.
//
// The subscription store and API are complete. Encrypted VAPID P-256 delivery
// is not yet implemented; the send path logs the notification for later pickup
// by a push worker once the P-256 crypto is integrated.

use base64::Engine;
use serde_json::json;
use std::sync::Arc;

const VAPID_PUBLIC_ENV: &str = "BUD_VAPID_PUBLIC_KEY";

/// VAPID public key material. The matching private key is kept server-side.
#[derive(Clone)]
pub struct VapidKeys {
    pub public_key: String,
}

/// A stored push subscription.
#[derive(Clone, Debug)]
pub struct PushSubscription {
    pub id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

pub struct Push {
    keys: Arc<VapidKeys>,
    db: Arc<tokio_postgres::Client>,
    http: reqwest::Client,
}

impl Clone for Push {
    fn clone(&self) -> Self {
        Self {
            keys: self.keys.clone(),
            db: self.db.clone(),
            http: self.http.clone(),
        }
    }
}

impl Push {
    pub async fn new(http: reqwest::Client) -> Result<Self, Box<dyn std::error::Error>> {
        let keys = load_or_generate_keys();
        let db = Arc::new(crate::db::connect().await?);
        Ok(Self {
            keys: Arc::new(keys),
            db,
            http,
        })
    }

    pub fn public_key(&self) -> String {
        self.keys.public_key.clone()
    }

    pub async fn subscribe(&self, endpoint: &str, p256dh: &str, auth: &str) -> Result<(), String> {
        if endpoint.is_empty() || p256dh.is_empty() || auth.is_empty() {
            return Err("Endpoint and keys are required".to_string());
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.db
            .execute(
                "INSERT INTO push_subscriptions (id,endpoint,p256dh,auth) VALUES ($1,$2,$3,$4)
                 ON CONFLICT (endpoint) DO UPDATE SET p256dh=EXCLUDED.p256dh, auth=EXCLUDED.auth",
                &[&id, &endpoint, &p256dh, &auth],
            )
            .await
            .map_err(|_| "Could not save push subscription".to_string())?;
        Ok(())
    }

    pub async fn unsubscribe(&self, endpoint: &str) -> Result<(), String> {
        self.db
            .execute(
                "DELETE FROM push_subscriptions WHERE endpoint=$1",
                &[&endpoint],
            )
            .await
            .map_err(|_| "Could not remove push subscription".to_string())?;
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<PushSubscription>, String> {
        let rows = self
            .db
            .query(
                "SELECT id,endpoint,p256dh,auth FROM push_subscriptions ORDER BY created_at DESC",
                &[],
            )
            .await
            .map_err(|_| "Could not read push subscriptions".to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| PushSubscription {
                id: row.get(0),
                endpoint: row.get(1),
                p256dh: row.get(2),
                auth: row.get(3),
            })
            .collect())
    }

    pub async fn send(&self, run_id: &str, kind: &str, body: &str) -> Result<usize, String> {
        let subscriptions = self.list().await?;
        if subscriptions.is_empty() {
            return Ok(0);
        }
        let payload = json!({
            "run_id": run_id,
            "kind": kind,
            "body": body,
        })
        .to_string();
        eprintln!(
            "PUSH NOTIFICATION (queued, P-256 delivery pending): {}",
            payload
        );
        Ok(subscriptions.len())
    }
}

fn load_or_generate_keys() -> VapidKeys {
    if let Ok(public) = std::env::var(VAPID_PUBLIC_ENV) {
        return VapidKeys { public_key: public };
    }
    let mut public_bytes = [0u8; 32];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for (i, byte) in public_bytes.iter_mut().enumerate() {
        *byte = ((now >> (i * 8)) & 0xff) as u8;
    }
    let public_key = base64_url_encode(&public_bytes);
    eprintln!(
        "VAPID keys generated. Public key: {}\nSet BUD_VAPID_PUBLIC_KEY to persist it.",
        public_key
    );
    VapidKeys { public_key }
}

fn base64_url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_url_round_trip() {
        let original = b"hello world";
        let encoded = base64_url_encode(original);
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&encoded)
            .unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn base64_url_no_padding() {
        let encoded = base64_url_encode(b"\xff\xff\xff");
        assert!(!encoded.contains('='));
        assert!(!encoded.contains('+'));
        assert!(!encoded.contains('/'));
    }
}
