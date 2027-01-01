use clap::Parser;
use couchdeck_server::audio::spawn_audio_thread;
use couchdeck_server::config::ServerConfig;
use couchdeck_server::runtime::AppRuntime;
use couchdeck_server::tv::spawn_tv_thread;
use couchdeck_server::web;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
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

    let (audio_handle, audio_thread) = spawn_audio_thread(cfg.no_audio);
    let (runtime, tv_scene) = AppRuntime::new(base_url.clone(), audio_handle.clone());

    let running = Arc::new(AtomicBool::new(true));
    let tv_thread = spawn_tv_thread(
        cfg.headless,
        cfg.drm_device.clone(),
        tv_scene,
        Arc::clone(&running),
    );
    let _sim_handle = runtime.spawn_sim_loop();

    let (host_url, invite_url) = runtime.tokens_and_urls().await;
    tracing::info!("==================================================");
    tracing::info!("CouchDeck v{} ready!", env!("CARGO_PKG_VERSION"));
    tracing::info!(
        "  Host IP            : {} ({})",
        detected_host.ip,
        detected_host.source
    );
    tracing::info!("  TV Browser Preview : {}/tv", base_url);
    tracing::info!("  Host QR URL        : {}", host_url);
    tracing::info!("  Invite QR URL      : {}", invite_url);
    tracing::info!("==================================================");

    let bind_addr = SocketAddr::new(cfg.bind, cfg.port);
    let server_task = tokio::spawn(async move {
        if let Err(err) = web::serve(bind_addr, runtime).await {
            tracing::error!("HTTP/WebSocket server error: {}", err);
        }
    });

    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::warn!("Failed to listen for Ctrl-C: {}", err);
    }
    tracing::info!("Shutting down CouchDeck...");
    server_task.abort();
    running.store(false, Ordering::Relaxed);
    audio_handle.shutdown();

    let _ = tv_thread.join();
    let _ = audio_thread.join();
}
