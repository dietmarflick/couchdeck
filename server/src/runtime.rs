use crate::audio::AudioHandle;
use crate::games::{AudioCommand, GameRegistry, Minigame};
use crate::lobby::LobbyState;
use crate::tv::TvSceneBuffer;
use protocol::{
    ClientMessage, GameInput, GameRenderSnapshot, LobbyPhase, MatchOutcome, PlayerId,
    ServerMessage, TouchLayoutSpec, TvViewSnapshot, PROTOCOL_VERSION,
};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Mutex};

pub const SIM_HZ: u32 = 120;
pub const SIM_DT: f32 = 1.0 / SIM_HZ as f32;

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
    tv_broadcast: broadcast::Sender<String>,
    audio: AudioHandle,
}

impl AppRuntime {
    pub fn new(base_url: String, audio: AudioHandle) -> (Self, Arc<RwLock<TvSceneBuffer>>) {
        let lobby = LobbyState::new();
        let (qr_url, qr_caption) = lobby.active_qr(&base_url);
        let initial_tv = TvViewSnapshot {
            lobby: lobby.snapshot(),
            qr_url,
            qr_caption,
            game: None,
            outcome: None,
        };
        let tv_scene = Arc::new(RwLock::new(TvSceneBuffer {
            prev_game: None,
            curr: initial_tv,
            updated_at: Instant::now(),
            sim_dt_secs: SIM_DT,
        }));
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
            tv_broadcast,
            audio,
        };
        (runtime, tv_scene)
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
        core.clients.insert(outcome.player_id, tx);

        self.broadcast_lobby_locked(&core);
        self.publish_tv_locked(&core, None);
        Ok(outcome.player_id)
    }

    pub async fn handle_message(&self, player_id: PlayerId, msg: ClientMessage) {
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
                                }
                            }
                            core.last_outcome = None;
                            core.active_game = Some(game);
                            self.broadcast_lobby_locked(&core);
                            self.publish_tv_locked(&core, None);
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
            ClientMessage::GameInput(input) => {
                if let Some(game) = core.active_game.as_mut() {
                    game.handle_input(player_id, input);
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

    pub async fn handle_disconnect(&self, player_id: PlayerId) {
        let mut core = self.core.lock().await;
        core.clients.remove(&player_id);
        core.lobby.disconnect(player_id);
        if core.lobby.phase == LobbyPhase::AwaitingHost {
            core.active_game = None;
            self.audio.send(AudioCommand::SilenceContinuous);
        }
        self.broadcast_lobby_locked(&core);
        self.publish_tv_locked(&core, None);
    }

    /// Spawns the authoritative 120 Hz fixed-timestep simulation loop.
    pub fn spawn_sim_loop(&self) -> tokio::task::JoinHandle<()> {
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_micros(8_333));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut tick_count: u64 = 0;

            loop {
                ticker.tick().await;
                tick_count = tick_count.wrapping_add(1);

                let mut core = runtime.core.lock().await;
                if core.lobby.phase != LobbyPhase::Playing {
                    continue;
                }

                let (prev_render, tick_out, hud_snap, finished_outcome) = {
                    let Some(game) = core.active_game.as_mut() else {
                        continue;
                    };
                    let prev = game.render_snapshot();
                    let out = game.tick(SIM_DT);
                    let hud = if tick_count.is_multiple_of(8) {
                        Some(game.hud_snapshot())
                    } else {
                        None
                    };
                    (prev, out, hud, None::<MatchOutcome>)
                };
                let _ = finished_outcome;

                for cmd in tick_out.audio_commands {
                    runtime.audio.send(cmd);
                }

                if let Some(hud) = hud_snap {
                    for tx in core.clients.values() {
                        let _ = tx.send(ServerMessage::GameHudUpdate(hud.clone()));
                    }
                }

                if let Some(outcome) = tick_out.finished {
                    core.lobby.finish_game();
                    core.last_outcome = Some(outcome.clone());
                    for tx in core.clients.values() {
                        let _ = tx.send(ServerMessage::MatchEnded(outcome.clone()));
                    }
                    runtime.broadcast_lobby_locked(&core);
                    runtime.publish_tv_locked(&core, Some(prev_render));
                } else {
                    // Always update native TV double buffer at 120 Hz for silky 60 Hz interpolation.
                    runtime.publish_tv_native_only(&core, Some(prev_render));
                    // Push /ws/tv browser preview at 60 Hz (every 2nd tick) for silky desktop/WSL2 rendering.
                    if tick_count.is_multiple_of(2) {
                        runtime.broadcast_tv_json_locked();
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

    fn publish_tv_native_only(&self, core: &SessionCore, prev_game: Option<GameRenderSnapshot>) {
        let (qr_url, qr_caption) = core.lobby.active_qr(&core.base_url);
        let snap = TvViewSnapshot {
            lobby: core.lobby.snapshot(),
            qr_url,
            qr_caption,
            game: core.active_game.as_ref().map(|g| g.render_snapshot()),
            outcome: core.last_outcome.clone(),
        };
        let mut guard = self.tv_scene.write().unwrap();
        guard.prev_game = prev_game;
        guard.curr = snap;
        guard.updated_at = Instant::now();
        guard.sim_dt_secs = SIM_DT;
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
