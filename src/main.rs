use std::sync::Arc;

use querymind::ai::AiClient;
use querymind::connections::allowed_dir::AllowedDir;
use querymind::connections::manager::ConnectionManager;
use querymind::{AppState, app_db, config::Config, handlers};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("querymind=info,tower_http=info")),
        )
        .init();

    let config = Config::from_env()?;
    let pool = app_db::connect(&config.database_path).await?;
    tracing::info!(path = %config.database_path.display(), "application database ready");

    let allowed = AllowedDir::new(&config.databases_dir)
        .await
        .map_err(|err| {
            format!(
                "cannot use databases folder {}: {err}",
                config.databases_dir.display()
            )
        })?;
    tracing::info!(dir = %config.databases_dir.display(), "databases folder ready");
    let connections = ConnectionManager::new(allowed);

    let ai = AiClient::from_settings(&config.ai)
        .map_err(|err| format!("cannot set up the AI client: {err}"))?
        .map(Arc::new);
    match &ai {
        Some(client) => tracing::info!(
            model = client.model(),
            base_url = %config.ai.base_url,
            "AI provider configured"
        ),
        None => tracing::warn!(
            "QUERYMIND_AI_API_KEY is not set: asking questions is disabled until it is configured"
        ),
    }

    let app = handlers::router(
        AppState {
            app_db: pool.clone(),
            connections: connections.clone(),
            ai,
            query_limits: config.query_limits,
        },
        &config.static_dir,
    );

    let listener = TcpListener::bind(config.bind_addr).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);

    // Once the shutdown signal fires, stop accepting connections and wait
    // for in-flight requests to finish before returning.
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    connections.disconnect().await;
    pool.close().await;
    tracing::info!("shutdown complete");
    Ok(())
}

/// Resolves on Ctrl+C, or on SIGTERM on Unix (sent by `systemctl stop`).
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(%err, "failed to listen for Ctrl+C");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                sigterm.recv().await;
            }
            Err(err) => {
                tracing::error!(%err, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
