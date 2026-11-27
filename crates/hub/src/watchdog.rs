//! Heartbeats to the watchdog Worker (Cloudflare), which alerts phones if the hub goes quiet.
//!
//! Every minute the hub tells the Worker it's alive and hands it what it needs to send a
//! "hub unreachable" push on its own: the phones' push endpoints and the VAPID key pair.
//! If the Worker says it had declared the hub down, the hub announces it's back.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use wsm_protocol::PushNotification;

use crate::state::Hub;

const EVERY: Duration = Duration::from_secs(60);

/// Where the watchdog lives and the secret it shares with this hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogConfig {
    pub url: String,
    pub secret: String,
}

#[derive(Serialize)]
struct Vapid<'a> {
    private: &'a str,
    public: &'a str,
    subject: &'a str,
}

#[derive(Serialize)]
struct Heartbeat<'a> {
    hub_name: &'a str,
    endpoints: Vec<String>,
    vapid: Vapid<'a>,
}

#[derive(Deserialize)]
struct HeartbeatReply {
    #[serde(default)]
    was_down: bool,
}

pub async fn run(hub: Arc<Hub>, config: watch::Receiver<Option<WatchdogConfig>>, hub_name: String, subject: String) {
    let http = match reqwest::Client::builder().timeout(Duration::from_secs(20)).build() {
        Ok(c) => c,
        Err(e) => return tracing::error!("watchdog disabled: {e}"),
    };
    let mut tick = tokio::time::interval(EVERY);
    let mut last_error: Option<String> = None;
    loop {
        tick.tick().await;
        let Some(cfg) = config.borrow().clone() else { continue };
        let Some(push) = hub.push.get() else { continue };
        let endpoints = hub.store.subscriptions().unwrap_or_default().into_iter().map(|s| s.endpoint).collect();
        let body = Heartbeat {
            hub_name: &hub_name,
            endpoints,
            vapid: Vapid { private: push.private_key(), public: &push.public_b64, subject: &subject },
        };
        let result = http
            .post(format!("{}/heartbeat", cfg.url.trim_end_matches('/')))
            .bearer_auth(&cfg.secret)
            .json(&body)
            .send()
            .await;
        match result {
            Ok(resp) if resp.status().is_success() => {
                if last_error.take().is_some() {
                    tracing::info!("watchdog heartbeats are getting through again");
                }
                if resp.json::<HeartbeatReply>().await.is_ok_and(|r| r.was_down) {
                    tracing::info!("watchdog had reported the hub down; announcing it's back");
                    hub.broadcast(PushNotification {
                        title: format!("{hub_name} is back online"),
                        body: "The hub is checking in again.".into(),
                        tag: Some("hub-down".into()),
                        url: Some("#/".into()),
                    });
                }
            }
            Ok(resp) => {
                let msg = format!("watchdog answered {}", resp.status());
                if last_error.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("{msg}");
                }
                last_error = Some(msg);
            }
            Err(e) => {
                let msg = format!("watchdog unreachable: {e}");
                if last_error.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("{msg}");
                }
                last_error = Some(msg);
            }
        }
    }
}
