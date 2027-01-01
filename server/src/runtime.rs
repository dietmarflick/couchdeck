use crate::audio::AudioHandle;
use crate::games::{AudioCommand, GameRegistry, Minigame};
use crate::lobby::LobbyState;
use crate::tv::{TvSceneBuffer, TvWakeup};
use protocol::{
    ClientMessage, GameInput, GameRenderSnapshot, LobbyPhase, MatchOutcome, PlayerId,
    ServerMessage, TouchLayoutSpec, TvViewSnapshot, PROTOCOL_VERSION,
};
use std::collections::HashMap;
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
}

impl AppRuntime {
    pub fn new(
        base_url: String,
        audio: AudioHandle,
    ) -> (Self, Arc<RwLock<TvSceneBuffer>>, Arc<TvWakeup>) {
        let lobby = LobbyState::new();
        let initial_tv = TvViewSnapshot {
            engine_running: false,
            lobby: lobby.snapshot(),
            qr_url: None,
            qr_caption: None,
            game: None,
            outcome: None,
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

    /// Resets the lobby with fresh QR tokens and marks the engine active.
    pub async fn reset_for_start(&self) {
        let mut core = self.core.lock().await;
        core.lobby = LobbyState::new();
        core.active_game = None;
        core.last_outcome = None;
        core.clients.clear();
        core.started_at = Instant::now();
        self.engine_running.store(true, Ordering::Relaxed);
        self.publish_tv_locked(&core, None);
    }

    /// Transitions into 0% CPU standby, disconnecting active controllers and
    /// notifying `/tv` browsers that the display is off.
    pub async fn enter_standby(&self) {
        self.engine_running.store(false, Ordering::Relaxed);
        self.sim_wake.notify_waiters();
        let mut core = self.core.lock().await;
        core.active_game = None;
        core.last_outcome = None;
        self.audio.send(AudioCommand::SilenceContinuous);
        for tx in core.clients.values() {
            let _ = tx.send(ServerMessage::Error {
                message: "Display turned off — CouchDeck is now in standby.".into(),
            });
        }
        core.clients.clear();
        core.lobby = LobbyState::new();
        self.publish_tv_locked(&core, None);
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
                ClientMessage::StopEngine => {
                    if core.lobby.host_id() == Some(player_id) {
                        trigger_stop = true;
                    } else {
                        Self::send_error(
                            &core,
                            player_id,
                            "Only the Host can turn off the display.".into(),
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
