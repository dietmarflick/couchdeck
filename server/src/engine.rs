use crate::audio::{start_audio_thread, AudioHandle, AudioThreadGuard};
use crate::runtime::AppRuntime;
use crate::tv::{power_off_hdmi_standby, spawn_tv_thread, TvSceneBuffer, TvWakeup};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub headless: bool,
    pub drm_device: Option<String>,
    pub no_audio: bool,
}

struct RunningEngine {
    sim_task: tokio::task::JoinHandle<()>,
    tv_running: Arc<AtomicBool>,
    tv_power_off_on_stop: Arc<AtomicBool>,
    tv_thread: Option<JoinHandle<()>>,
    audio_guard: AudioThreadGuard,
}

/// Manages the lifecycle of CouchDeck's active game engine, 120 Hz simulation
/// loop, real-time audio thread, and DRM/KMS HDMI display output.
///
/// When stopped (Standby), zero engine/audio/render threads exist (0.0% CPU)
/// and HDMI output is powered off (CRTC/DPMS disabled).
pub struct EngineController {
    options: EngineOptions,
    runtime: AppRuntime,
    tv_scene: Arc<RwLock<TvSceneBuffer>>,
    tv_wakeup: Arc<TvWakeup>,
    audio_handle: AudioHandle,
    running: Mutex<Option<RunningEngine>>,
}

impl EngineController {
    pub fn new(
        runtime: AppRuntime,
        tv_scene: Arc<RwLock<TvSceneBuffer>>,
        tv_wakeup: Arc<TvWakeup>,
        audio_handle: AudioHandle,
        options: EngineOptions,
    ) -> Arc<Self> {
        let ctrl = Arc::new(Self {
            options,
            runtime: runtime.clone(),
            tv_scene,
            tv_wakeup,
            audio_handle,
            running: Mutex::new(None),
        });

        // Wire Host-initiated StopEngine callback without creating an Arc cycle.
        let weak = Arc::downgrade(&ctrl);
        runtime.set_stop_requester(Arc::new(move || {
            if let Some(strong) = weak.upgrade() {
                tokio::spawn(async move {
                    strong.stop(true).await;
                });
            }
        }));

        ctrl
    }

    pub fn runtime(&self) -> &AppRuntime {
        &self.runtime
    }

    pub fn is_running(&self) -> bool {
        self.runtime.is_engine_running()
    }

    /// Powers off HDMI once on initial `--standby` boot so Raspberry Pi TVs go
    /// straight to sleep without spawning a render thread.
    pub fn power_off_initial_standby(&self) {
        power_off_hdmi_standby(self.options.headless, self.options.drm_device.as_deref());
    }

    /// Starts the game engine, audio thread, simulation loop, and HDMI display.
    /// Returns `true` if transitioned from Standby -> Active, `false` if already running.
    pub async fn start(&self) -> bool {
        let mut guard = self.running.lock().await;
        if guard.is_some() {
            return false;
        }

        self.runtime.reset_for_start().await;

        let audio_guard = start_audio_thread(self.options.no_audio, self.audio_handle.clone());
        let tv_running = Arc::new(AtomicBool::new(true));
        let tv_power_off_on_stop = Arc::new(AtomicBool::new(false));
        let tv_thread = spawn_tv_thread(
            self.options.headless,
            self.options.drm_device.clone(),
            Arc::clone(&self.tv_scene),
            Arc::clone(&self.tv_wakeup),
            Arc::clone(&tv_running),
            Arc::clone(&tv_power_off_on_stop),
        );
        let sim_task = self.runtime.spawn_sim_loop();

        *guard = Some(RunningEngine {
            sim_task,
            tv_running,
            tv_power_off_on_stop,
            tv_thread,
            audio_guard,
        });

        let (host_url, invite_url) = self.runtime.tokens_and_urls().await;
        tracing::info!("Engine STARTED (HDMI & game services active)");
        tracing::info!("  Host QR URL   : {}", host_url);
        tracing::info!("  Invite QR URL : {}", invite_url);
        true
    }

    /// Stops the game engine, audio thread, simulation loop, and optionally
    /// powers off HDMI display output (DPMS/CRTC off) for 0% CPU standby.
    /// Returns `true` if transitioned from Active -> Standby, `false` if already stopped.
    pub async fn stop(&self, power_off_display: bool) -> bool {
        let taken = {
            let mut guard = self.running.lock().await;
            guard.take()
        };

        let Some(mut engine) = taken else {
            return false;
        };

        self.runtime.enter_standby().await;
        engine.sim_task.abort();
        engine
            .tv_power_off_on_stop
            .store(power_off_display, Ordering::Relaxed);
        engine.tv_running.store(false, Ordering::Relaxed);
        self.tv_wakeup.notify();

        let tv_thread = engine.tv_thread.take();
        let mut audio_guard = engine.audio_guard;

        // Join OS threads off the Tokio async worker pool.
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(handle) = tv_thread {
                let _ = handle.join();
            }
            audio_guard.stop();
        })
        .await;

        tracing::info!(
            "Engine STOPPED — entered 0% CPU standby (hdmi_power_off={})",
            power_off_display
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{ClientMessage, ServerMessage, PROTOCOL_VERSION};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn standby_blocks_players_and_host_stop_engine_returns_to_standby() {
        let audio = AudioHandle::detached();
        let (runtime, tv_scene, tv_wakeup) =
            AppRuntime::new("http://127.0.0.1:8811".into(), audio.clone());
        let engine = EngineController::new(
            runtime.clone(),
            tv_scene,
            tv_wakeup,
            audio,
            EngineOptions {
                headless: true,
                drm_device: None,
                no_audio: true,
            },
        );

        assert!(!engine.is_running());
        assert!(!runtime.current_tv_snapshot().engine_running);

        // Hello rejected in standby
        let (tx, _rx) = mpsc::unbounded_channel::<ServerMessage>();
        assert!(runtime
            .handle_hello(PROTOCOL_VERSION, "ANYTOKEN", None, tx)
            .await
            .is_err());

        // Start engine -> active
        assert!(engine.start().await);
        assert!(engine.is_running());
        assert!(runtime.current_tv_snapshot().engine_running);

        // Connect Host and Guest
        let (host_url, join_url) = runtime.tokens_and_urls().await;
        let host_token = host_url.split("token=").nth(1).unwrap().to_string();
        let join_token = join_url.split("token=").nth(1).unwrap().to_string();

        let (htx, _hrx) = mpsc::unbounded_channel();
        let host_id = runtime
            .handle_hello(PROTOCOL_VERSION, &host_token, None, htx)
            .await
            .unwrap();
        let (ptx, mut prx) = mpsc::unbounded_channel();
        let p2_id = runtime
            .handle_hello(PROTOCOL_VERSION, &join_token, None, ptx)
            .await
            .unwrap();

        // Non-host cannot stop the engine
        runtime
            .handle_message(p2_id, ClientMessage::StopEngine)
            .await;
        assert!(engine.is_running());
        let mut saw_error = false;
        while let Ok(msg) = prx.try_recv() {
            if matches!(msg, ServerMessage::Error { .. }) {
                saw_error = true;
            }
        }
        assert!(saw_error, "non-host StopEngine should return an error");

        // Host sends StopEngine -> transitions cleanly to standby
        runtime
            .handle_message(host_id, ClientMessage::StopEngine)
            .await;
        for _ in 0..50 {
            if !engine.is_running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!engine.is_running());
        assert!(!runtime.current_tv_snapshot().engine_running);
    }
}
