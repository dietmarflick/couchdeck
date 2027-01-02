use clap::Parser;
use couchdeck_server::admin::AdminAuth;
use couchdeck_server::audio::AudioHandle;
use couchdeck_server::config::ServerConfig;
use couchdeck_server::engine::{EngineController, EngineOptions};
use couchdeck_server::runtime::AppRuntime;
use couchdeck_server::web::{self, WebState};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cfg = ServerConfig::parse();
    let detected_host = cfg.advertise_host_with_source();
    let base_url = format!("http://{}:{}", detected_host.ip, cfg.port);

    let admin_auth = match AdminAuth::from_config(
        cfg.admin_password_hash.as_deref(),
        cfg.admin_password.as_deref(),
    ) {
        Ok(auth) => Arc::new(auth),
        Err(err) => {
            tracing::error!("Admin authentication configuration error: {}", err);
            std::process::exit(1);
        }
    };

    if cfg.standby && !admin_auth.is_configured() {
        tracing::warn!(
            "Running in --standby without an admin password! Set --admin-password or \
             COUCHDECK_ADMIN_PASSWORD_HASH so the browser portal can start the engine."
        );
    }

    let state_dir = cfg.resolve_state_dir();
    let audio_handle = AudioHandle::detached();
    let (runtime, tv_scene, tv_wakeup) =
        AppRuntime::with_state_dir(base_url.clone(), audio_handle.clone(), Some(state_dir));
    let engine = EngineController::new(
        runtime.clone(),
        tv_scene,
        tv_wakeup,
        audio_handle,
        EngineOptions {
            headless: cfg.headless,
            drm_device: cfg.drm_device.clone(),
            no_audio: cfg.no_audio,
        },
    );

    if cfg.standby {
        engine.power_off_initial_standby();
        tracing::info!("==================================================");
        tracing::info!(
            "CouchDeck v{} ready in STANDBY (0% CPU)",
            env!("CARGO_PKG_VERSION")
        );
        tracing::info!(
            "  Host IP            : {} ({})",
            detected_host.ip,
            detected_host.source
        );
        tracing::info!("  Admin Control      : {}/", base_url);
        tracing::info!("  TV Browser Preview : {}/tv", base_url);
        tracing::info!("==================================================");
    } else {
        engine.start().await;
        let (host_url, invite_url) = runtime.tokens_and_urls().await;
        tracing::info!("==================================================");
        tracing::info!("CouchDeck v{} ready!", env!("CARGO_PKG_VERSION"));
        tracing::info!(
            "  Host IP            : {} ({})",
            detected_host.ip,
            detected_host.source
        );
        tracing::info!("  Admin Control      : {}/", base_url);
        tracing::info!("  TV Browser Preview : {}/tv", base_url);
        tracing::info!("  Host QR URL        : {}", host_url);
        tracing::info!("  Invite QR URL      : {}", invite_url);
        tracing::info!("==================================================");
    }

    let web_state = WebState {
        runtime,
        engine: Arc::clone(&engine),
        admin: admin_auth,
    };

    let bind_addr = SocketAddr::new(cfg.bind, cfg.port);
    let server_task = tokio::spawn(async move {
        if let Err(err) = web::serve(bind_addr, web_state).await {
            tracing::error!("HTTP/WebSocket server error: {}", err);
        }
    });

    wait_for_shutdown_signal().await;
    tracing::info!("Shutting down CouchDeck...");
    server_task.abort();
    engine.stop(false).await;
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
