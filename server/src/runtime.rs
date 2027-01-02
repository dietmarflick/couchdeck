use crate::audio::AudioHandle;
use crate::config::{load_display_calibration, save_display_calibration};
use crate::games::{AudioCommand, GameRegistry, Minigame};
use crate::lobby::LobbyState;
use crate::tv::{TvSceneBuffer, TvWakeup};
use protocol::{
    ClientMessage, GameInput, GameRenderSnapshot, LobbyPhase, MatchOutcome, PlayerId,
    ServerMessage, TouchLayoutSpec, TvViewSnapshot, PROTOCOL_VERSION,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Mutex, Notify};

pub const SIM_HZ: u32 = 120;
pub const SIM_DT: f32 = 1.0 / SIM_HZ as f32;

type StopCallback = Arc<dyn Fn() + Send + Sync>;

struct SessionCore {
    lobby: LobbyState,
    active_game: Option<Box<dyn Minigame>>,
    last_outcome: Option<MatchOutcome>,
    clients: HashMap<PlayerId, mpsc::UnboundedSender<ServerMessage>>,
    base_url: String,
    started_at: Instant,
}

#[derive(Clone)]
pub struct AppRuntime {
    core: Arc<Mutex<SessionCore>>,
    tv_scene: Arc<RwLock<TvSceneBuffer>>,
    tv_wakeup: Arc<TvWakeup>,
    tv_broadcast: broadcast::Sender<String>,
    audio: AudioHandle,
    engine_running: Arc<AtomicBool>,
    sim_wake: Arc<Notify>,
    stop_requester: Arc<StdMutex<Option<StopCallback>>>,
    state_dir: Option<PathBuf>,
}

impl AppRuntime {
    pub fn new(
        base_url: String,
        audio: AudioHandle,
    ) -> (Self, Arc<RwLock<TvSceneBuffer>>, Arc<TvWakeup>) {
        Self::with_state_dir(base_url, audio, None)
    }

    pub fn with_state_dir(
        base_url: String,
        audio: AudioHandle,
        state_dir: Option<PathBuf>,
    ) -> (Self, Arc<RwLock<TvSceneBuffer>>, Arc<TvWakeup>) {
        let initial_cal = state_dir
            .as_deref()
            .map(load_display_calibration)
            .unwrap_or_default();
        let lobby = LobbyState::with_calibration(initial_cal);
        let initial_tv = TvViewSnapshot {
            engine_running: false,
            lobby: lobby.snapshot(),
            qr_url: None,
            qr_caption: None,
            game: None,
            outcome: None,
            calibration: lobby.calibration,
            calibrating: false,
        };
        let tv_scene = Arc::new(RwLock::new(TvSceneBuffer {
            prev_game: None,
            curr: initial_tv,
            updated_at: Instant::now(),
            sim_dt_secs: SIM_DT,
        }));
        let tv_wakeup = Arc::new(TvWakeup::new());
        let (tv_broadcast, _) = broadcast::channel(32);

        let runtime = Self {
            core: Arc::new(Mutex::new(SessionCore {
                lobby,
                active_game: None,
                last_outcome: None,
                clients: HashMap::new(),
                base_url,
                started_at: Instant::now(),
            })),
            tv_scene: Arc::clone(&tv_scene),
            tv_wakeup: Arc::clone(&tv_wakeup),
            tv_broadcast,
            audio,
            engine_running: Arc::new(AtomicBool::new(false)),
            sim_wake: Arc::new(Notify::new()),
            stop_requester: Arc::new(StdMutex::new(None)),
            state_dir,
        };
        (runtime, tv_scene, tv_wakeup)
    }

    pub fn set_stop_requester(&self, cb: StopCallback) {
        if let Ok(mut guard) = self.stop_requester.lock() {
            *guard = Some(cb);
        }
    }

    pub fn is_engine_running(&self) -> bool {
        self.engine_running.load(Ordering::Relaxed)
    }

    pub fn audio_handle(&self) -> AudioHandle {
        self.audio.clone()
    }

    /// Resets the lobby with fresh QR tokens and marks the engine active (preserving calibration).
    pub async fn reset_for_start(&self) {
        let mut core = self.core.lock().await;
        let saved_cal = core.lobby.calibration;
        core.lobby = LobbyState::with_calibration(saved_cal);
        core.active_game = None;
        core.last_outcome = None;
        core.clients.clear();
        core.started_at = Instant::now();
        self.engine_running.store(true, Ordering::Relaxed);
        self.publish_tv_locked(&core, None);
    }

    /// Transitions into 0% CPU standby, disconnecting active controllers and
    /// notifying `/tv` browsers that the display is off (preserving calibration).
    pub async fn enter_standby(&self) {
        self.engine_running.store(false, Ordering::Relaxed);
        self.sim_wake.notify_waiters();
        let mut core = self.core.lock().await;
        let saved_cal = core.lobby.calibration;
        core.active_game = None;
        core.last_outcome = None;
        self.audio.send(AudioCommand::SilenceContinuous);
        for tx in core.clients.values() {
            let _ = tx.send(ServerMessage::Error {
                message: "Display turned off — CouchDeck is now in standby.".into(),
            });
        }
        core.clients.clear();
        core.lobby = LobbyState::with_calibration(saved_cal);
        self.publish_tv_locked(&core, None);
    }

    /// Aborts any currently running match from the Admin control panel.
    pub async fn admin_abort_game(&self) -> bool {
        if !self.is_engine_running() {
            return false;
        }
        let mut core = self.core.lock().await;
        if !core.lobby.admin_abort_game() {
            return false;
        }
        core.active_game = None;
        core.last_outcome = None;
        self.audio.send(AudioCommand::SilenceContinuous);
        for tx in core.clients.values() {
            let _ = tx.send(ServerMessage::GameAborted {
                by_name: "Admin".into(),
            });
        }
        self.broadcast_lobby_locked(&core);
        self.publish_tv_locked(&core, None);
        true
    }

    pub async fn tokens_and_urls(&self) -> (String, String) {
        let core = self.core.lock().await;
        (
            format!("{}/?token={}", core.base_url, core.lobby.host_token),
            format!("{}/?token={}", core.base_url, core.lobby.join_token),
        )
    }

    pub fn subscribe_tv(&self) -> broadcast::Receiver<String> {
        self.tv_broadcast.subscribe()
    }

    pub fn current_tv_snapshot(&self) -> TvViewSnapshot {
        self.tv_scene.read().unwrap().curr.clone()
    }

    pub async fn handle_hello(
        &self,
        protocol_version: u16,
        token: &str,
        reconnect_id: Option<&str>,
        tx: mpsc::UnboundedSender<ServerMessage>,
    ) -> Result<PlayerId, String> {
        if !self.is_engine_running() {
            return Err(
                "CouchDeck is currently in standby. Start it from the Admin page first.".into(),
            );
        }
        if protocol_version != PROTOCOL_VERSION {
            return Err(format!(
                "Protocol version mismatch (client={}, server={})",
                protocol_version, PROTOCOL_VERSION
            ));
        }

        let mut core = self.core.lock().await;
        let outcome = core.lobby.connect(token, reconnect_id)?;
        let seat = core
            .lobby
            .player(outcome.player_id)
            .and_then(|p| p.seat)
            .unwrap_or(0);

        let layout = if core.lobby.phase == LobbyPhase::Playing {
            core.active_game
                .as_ref()
                .map(|g| g.layout_for_seat(seat))
                .unwrap_or(TouchLayoutSpec::LobbyOnly)
        } else {
            TouchLayoutSpec::LobbyOnly
        };

        let _ = tx.send(ServerMessage::Welcome {
            player_id: outcome.player_id,
            role: outcome.role,
            reconnect_id: outcome.reconnect_id,
            needs_name: outcome.needs_name,
            layout,
        });
        if core.lobby.phase == LobbyPhase::Playing {
            if let Some(game) = core.active_game.as_ref() {
                let _ = tx.send(ServerMessage::GameHudUpdate(
                    game.hud_snapshot_for_player(outcome.player_id),
                ));
            }
        }
        core.clients.insert(outcome.player_id, tx);

        self.broadcast_lobby_locked(&core);
        self.publish_tv_locked(&core, None);
        Ok(outcome.player_id)
    }

    pub async fn handle_message(&self, player_id: PlayerId, msg: ClientMessage) {
        if !self.is_engine_running() {
            return;
        }

        let mut trigger_stop = false;

        {
            let mut core = self.core.lock().await;
            match msg {
                ClientMessage::Hello { .. } => {}
                ClientMessage::SetName { name } => match core.lobby.set_name(player_id, &name) {
                    Ok(()) => {
                        self.broadcast_lobby_locked(&core);
                        self.publish_tv_locked(&core, None);
                    }
                    Err(e) => Self::send_error(&core, player_id, e),
                },
                ClientMessage::SetCarColor { color } => {
                    match core.lobby.set_car_color(player_id, color) {
                        Ok(()) => {
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
                        }
                        Err(e) => Self::send_error(&core, player_id, e),
                    }
                }
                ClientMessage::SelectGame { game_id } => {
                    match core.lobby.select_game(player_id, game_id) {
                        Ok(()) => {
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
                        }
                        Err(e) => Self::send_error(&core, player_id, e),
                    }
                }
                ClientMessage::SetOption { key, value } => {
                    match core.lobby.set_option(player_id, key, value) {
                        Ok(()) => {
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
                        }
                        Err(e) => Self::send_error(&core, player_id, e),
                    }
                }
                ClientMessage::ToggleInviteQr { visible } => {
                    match core.lobby.toggle_invite_qr(player_id, visible) {
                        Ok(()) => {
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
                        }
                        Err(e) => Self::send_error(&core, player_id, e),
                    }
                }
                ClientMessage::StartGame => match core.lobby.start_game(player_id) {
                    Ok(slots) => {
                        let game_id = core.lobby.selected_game;
                        let mut game = GameRegistry::create(game_id);
                        let opts = core.lobby.current_options.clone();
                        match game.start(&slots, &opts) {
                            Ok(()) => {
                                let meta = game.metadata();
                                for slot in &slots {
                                    if let Some(tx) = core.clients.get(&slot.id) {
                                        let _ = tx.send(ServerMessage::GameStarted {
                                            game_id,
                                            layout: game.layout_for_seat(slot.seat),
                                            hud_hint: meta.hud_hint.clone(),
                                        });
                                        let _ = tx.send(ServerMessage::GameHudUpdate(
                                            game.hud_snapshot_for_player(slot.id),
                                        ));
                                    }
                                }
                                core.last_outcome = None;
                                core.active_game = Some(game);
                                self.broadcast_lobby_locked(&core);
                                self.publish_tv_locked(&core, None);
                                self.sim_wake.notify_one();
                            }
                            Err(e) => {
                                core.lobby.phase = LobbyPhase::Lobby;
                                Self::send_error(&core, player_id, e);
                            }
                        }
                    }
                    Err(e) => Self::send_error(&core, player_id, e),
                },
                ClientMessage::AbortGame => match core.lobby.abort_game(player_id) {
                    Ok(by_name) => {
                        core.active_game = None;
                        core.last_outcome = None;
                        self.audio.send(AudioCommand::SilenceContinuous);
                        for tx in core.clients.values() {
                            let _ = tx.send(ServerMessage::GameAborted {
                                by_name: by_name.clone(),
                            });
                        }
                        self.broadcast_lobby_locked(&core);
                        self.publish_tv_locked(&core, None);
                    }
                    Err(e) => Self::send_error(&core, player_id, e),
                },
                ClientMessage::ReturnToLobby => match core.lobby.return_to_lobby(player_id) {
                    Ok(()) => {
                        core.active_game = None;
                        core.last_outcome = None;
                        self.audio.send(AudioCommand::SilenceContinuous);
                        self.broadcast_lobby_locked(&core);
                        self.publish_tv_locked(&core, None);
                    }
                    Err(e) => Self::send_error(&core, player_id, e),
                },
                ClientMessage::SetCalibrationMode { active } => {
                    match core.lobby.set_calibration_mode(player_id, active) {
                        Ok(()) => {
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
                        }
                        Err(e) => Self::send_error(&core, player_id, e),
                    }
                }
                ClientMessage::SetDisplayCalibration(cal) => {
                    match core.lobby.set_calibration(player_id, cal) {
                        Ok(clamped) => {
                            if let Some(dir) = &self.state_dir {
                                if let Err(err) = save_display_calibration(dir, clamped) {
                                    tracing::warn!("Could not persist TV calibration: {}", err);
                                }
                            }
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
                        }
                        Err(e) => Self::send_error(&core, player_id, e),
                    }
                }
                ClientMessage::StopEngine => {
                    if core.lobby.is_connected_player(player_id) {
                        trigger_stop = true;
                    } else {
                        Self::send_error(
                            &core,
                            player_id,
                            "Only connected players can turn off the display.".into(),
                        );
                    }
                }
                ClientMessage::GameInput(input) => {
                    let is_discrete = matches!(input, GameInput::Battleship(_));
                    if let Some(game) = core.active_game.as_mut() {
                        game.handle_input(player_id, input);
                    }
                    if is_discrete {
                        self.broadcast_hud_locked(&core);
                        self.publish_tv_locked(&core, None);
                    }
                }
                ClientMessage::Ping { client_time_ms } => {
                    let server_time_ms = core.started_at.elapsed().as_millis() as u32;
                    if let Some(tx) = core.clients.get(&player_id) {
                        let _ = tx.send(ServerMessage::Pong {
                            client_time_ms,
                            server_time_ms,
                        });
                    }
                }
            }
        }

        if trigger_stop {
            if let Ok(guard) = self.stop_requester.lock() {
                if let Some(cb) = guard.as_ref() {
                    cb();
                }
            }
        }
    }

    pub async fn handle_disconnect(&self, player_id: PlayerId) {
        let mut core = self.core.lock().await;
        core.clients.remove(&player_id);
        if !self.is_engine_running() {
            return;
        }
        core.lobby.disconnect(player_id);
        if core.lobby.phase == LobbyPhase::AwaitingHost {
            core.active_game = None;
            self.audio.send(AudioCommand::SilenceContinuous);
        }
        self.broadcast_lobby_locked(&core);
        self.publish_tv_locked(&core, None);
    }

    /// Spawns the authoritative 120 Hz fixed-timestep simulation loop.
    /// Sleeps with 0% CPU on `sim_wake` whenever no match is actively playing!
    pub fn spawn_sim_loop(&self) -> tokio::task::JoinHandle<()> {
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut tick_count: u64 = 0;

            while runtime.is_engine_running() {
                // Sleep cleanly while in Lobby / AwaitingHost / PostGame (0% CPU)
                {
                    let core = runtime.core.lock().await;
                    if core.lobby.phase != LobbyPhase::Playing {
                        drop(core);
                        runtime.sim_wake.notified().await;
                        continue;
                    }
                }

                let mut ticker = tokio::time::interval(Duration::from_micros(8_333));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                loop {
                    ticker.tick().await;
                    if !runtime.is_engine_running() {
                        return;
                    }
                    tick_count = tick_count.wrapping_add(1);

                    let mut core = runtime.core.lock().await;
                    if core.lobby.phase != LobbyPhase::Playing {
                        break;
                    }

                    let (prev_render, tick_out, send_hud) = {
                        let Some(game) = core.active_game.as_mut() else {
                            break;
                        };
                        let prev = game.render_snapshot();
                        let out = game.tick(SIM_DT);
                        (prev, out, tick_count.is_multiple_of(8))
                    };

                    for cmd in tick_out.audio_commands {
                        runtime.audio.send(cmd);
                    }

                    if send_hud {
                        runtime.broadcast_hud_locked(&core);
                    }

                    if let Some(outcome) = tick_out.finished {
                        core.lobby.finish_game();
                        core.last_outcome = Some(outcome.clone());
                        for tx in core.clients.values() {
                            let _ = tx.send(ServerMessage::MatchEnded(outcome.clone()));
                        }
                        runtime.broadcast_lobby_locked(&core);
                        runtime.publish_tv_locked(&core, Some(prev_render));
                        break;
                    } else {
                        runtime.publish_tv_native_only(&core, Some(prev_render));
                        if tick_count.is_multiple_of(2) {
                            runtime.broadcast_tv_json_locked();
                        }
                    }
                }
            }
        })
    }

    fn send_error(core: &SessionCore, player_id: PlayerId, message: String) {
        if let Some(tx) = core.clients.get(&player_id) {
            let _ = tx.send(ServerMessage::Error { message });
        }
    }

    fn broadcast_lobby_locked(&self, core: &SessionCore) {
        let snap = core.lobby.snapshot();
        for tx in core.clients.values() {
            let _ = tx.send(ServerMessage::LobbyUpdate(snap.clone()));
        }
    }

    fn broadcast_hud_locked(&self, core: &SessionCore) {
        let Some(game) = core.active_game.as_ref() else {
            return;
        };
        for (&pid, tx) in &core.clients {
            let _ = tx.send(ServerMessage::GameHudUpdate(
                game.hud_snapshot_for_player(pid),
            ));
        }
    }

    fn publish_tv_native_only(&self, core: &SessionCore, prev_game: Option<GameRenderSnapshot>) {
        let running = self.is_engine_running();
        let (qr_url, qr_caption) = if running {
            core.lobby.active_qr(&core.base_url)
        } else {
            (None, None)
        };
        let snap = TvViewSnapshot {
            engine_running: running,
            lobby: core.lobby.snapshot(),
            qr_url,
            qr_caption,
            game: if running {
                core.active_game.as_ref().map(|g| g.render_snapshot())
            } else {
                None
            },
            outcome: if running {
                core.last_outcome.clone()
            } else {
                None
            },
            calibration: core.lobby.calibration,
            calibrating: running
                && core.lobby.calibrating
                && core.lobby.phase != LobbyPhase::Playing,
        };
        {
            let mut guard = self.tv_scene.write().unwrap();
            guard.prev_game = prev_game;
            guard.curr = snap;
            guard.updated_at = Instant::now();
            guard.sim_dt_secs = SIM_DT;
        }
        self.tv_wakeup.notify();
    }

    fn broadcast_tv_json_locked(&self) {
        if self.tv_broadcast.receiver_count() == 0 {
            return;
        }
        let snap = self.tv_scene.read().unwrap().curr.clone();
        if let Ok(json) = serde_json::to_string(&snap) {
            let _ = self.tv_broadcast.send(json);
        }
    }

    fn publish_tv_locked(&self, core: &SessionCore, prev_game: Option<GameRenderSnapshot>) {
        self.publish_tv_native_only(core, prev_game);
        self.broadcast_tv_json_locked();
    }

    #[allow(dead_code)]
    pub async fn inject_input_for_test(&self, player_id: PlayerId, input: GameInput) {
        self.handle_message(player_id, ClientMessage::GameInput(input))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{DisplayCalibration, GameId};

    #[tokio::test]
    async fn any_player_can_abort_all_games_and_calibration_persists() {
        let dir = std::env::temp_dir().join(format!(
            "couchdeck_rt_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let audio = AudioHandle::detached();
        let (runtime, _tv_scene, _tv_wakeup) =
            AppRuntime::with_state_dir("http://127.0.0.1:8811".into(), audio, Some(dir.clone()));

        runtime.reset_for_start().await;
        let (_host_url, join_url) = runtime.tokens_and_urls().await;
        let join_token = join_url.split("token=").nth(1).unwrap().to_string();

        let (tx1, mut rx1) = mpsc::unbounded_channel();
        let p1 = runtime
            .handle_hello(PROTOCOL_VERSION, &join_token, None, tx1)
            .await
            .unwrap();
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let p2 = runtime
            .handle_hello(PROTOCOL_VERSION, &join_token, None, tx2)
            .await
            .unwrap();

        runtime
            .handle_message(
                p1,
                ClientMessage::SetName {
                    name: "Alice".into(),
                },
            )
            .await;
        runtime
            .handle_message(p2, ClientMessage::SetName { name: "Bob".into() })
            .await;

        // Player 2 calibrates screen -> persists on disk and survives standby/restart
        let cal = DisplayCalibration {
            left_tenths: 35,
            right_tenths: 35,
            top_tenths: 25,
            bottom_tenths: 25,
        };
        runtime
            .handle_message(p2, ClientMessage::SetCalibrationMode { active: true })
            .await;
        assert!(runtime.current_tv_snapshot().calibrating);
        runtime
            .handle_message(p2, ClientMessage::SetDisplayCalibration(cal))
            .await;
        assert_eq!(runtime.current_tv_snapshot().calibration, cal);
        runtime
            .handle_message(p2, ClientMessage::SetCalibrationMode { active: false })
            .await;
        assert!(!runtime.current_tv_snapshot().calibrating);

        // Start & abort ALL THREE games (with alternating players starting/aborting)
        for game_id in [GameId::AirHockey, GameId::TopDownRacer, GameId::Battleship] {
            runtime
                .handle_message(p2, ClientMessage::SelectGame { game_id })
                .await;
            runtime.handle_message(p2, ClientMessage::StartGame).await;
            assert_eq!(
                runtime.current_tv_snapshot().lobby.phase,
                LobbyPhase::Playing
            );
            assert!(runtime.current_tv_snapshot().game.is_some());

            // Drain messages before abort
            while rx1.try_recv().is_ok() {}
            while rx2.try_recv().is_ok() {}

            // Player 1 aborts the match
            runtime.handle_message(p1, ClientMessage::AbortGame).await;
            assert_eq!(runtime.current_tv_snapshot().lobby.phase, LobbyPhase::Lobby);
            assert!(runtime.current_tv_snapshot().game.is_none());

            let mut p2_saw_abort = false;
            while let Ok(msg) = rx2.try_recv() {
                if matches!(msg, ServerMessage::GameAborted { ref by_name } if by_name == "Alice") {
                    p2_saw_abort = true;
                }
            }
            assert!(
                p2_saw_abort,
                "expected GameAborted broadcast for {:?}",
                game_id
            );
        }

        // Calibration persists across standby -> restart and fresh AppRuntime reload
        runtime.enter_standby().await;
        runtime.reset_for_start().await;
        assert_eq!(runtime.current_tv_snapshot().calibration, cal);

        let (reloaded, _, _) = AppRuntime::with_state_dir(
            "http://127.0.0.1:8811".into(),
            AudioHandle::detached(),
            Some(dir.clone()),
        );
        assert_eq!(reloaded.current_tv_snapshot().calibration, cal);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
