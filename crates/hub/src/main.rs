//! Standalone hub binary. Normally the hub runs inside the primary's `wsm` agent;
//! this is handy for development. Set `WSM_AGENT_TOKEN` to let an agent connect.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let config = wsm_hub::HubConfig {
        local_agent_token: std::env::var("WSM_AGENT_TOKEN").ok().filter(|t| !t.is_empty()),
        ..Default::default()
    };
    wsm_hub::run(config, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}
