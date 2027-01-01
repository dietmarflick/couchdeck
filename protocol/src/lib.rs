pub mod tracks;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

/// Wire protocol version checked during WebSocket handshake.
pub const PROTOCOL_VERSION: u16 = 4;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("binary serialization error: {0}")]
    Codec(#[from] bincode::Error),
}

pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtocolError> {
    Ok(bincode::serialize(value)?)
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, ProtocolError> {
    Ok(bincode::deserialize(bytes)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PlayerId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayerRole {
    Host,
    Player,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
}

/// Registered minigames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GameId {
    AirHockey,
    TopDownRacer,
    Battleship,
}

impl GameId {
    pub fn display_name(self) -> &'static str {
        match self {
            GameId::AirHockey => "Air Hockey",
            GameId::TopDownRacer => "Top-Down Racer",
            GameId::Battleship => "Battleship",
        }
    }
}

/// Unique selectable car colors for Top-Down Racer (and general player identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CarColor {
    Red,
    Cyan,
    Yellow,
    Green,
    Orange,
    Magenta,
    Purple,
    White,
}

impl CarColor {
    pub const ALL: [CarColor; 8] = [
        CarColor::Red,
        CarColor::Cyan,
        CarColor::Yellow,
        CarColor::Green,
        CarColor::Orange,
        CarColor::Magenta,
        CarColor::Purple,
        CarColor::White,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CarColor::Red => "Red",
            CarColor::Cyan => "Cyan",
            CarColor::Yellow => "Yellow",
            CarColor::Green => "Green",
            CarColor::Orange => "Orange",
            CarColor::Magenta => "Magenta",
            CarColor::Purple => "Purple",
            CarColor::White => "White",
        }
    }

    pub fn rgb_u32(self) -> u32 {
        match self {
            CarColor::Red => 0x00EF_4444,
            CarColor::Cyan => 0x0006_B6D4,
            CarColor::Yellow => 0x00FA_CC15,
            CarColor::Green => 0x0022_C55E,
            CarColor::Orange => 0x00F9_7316,
            CarColor::Magenta => 0x00EC_4899,
            CarColor::Purple => 0x00A8_55F7,
            CarColor::White => 0x00F8_FAFC,
        }
    }

    pub fn css_hex(self) -> &'static str {
        match self {
            CarColor::Red => "#ef4444",
            CarColor::Cyan => "#06b6d4",
            CarColor::Yellow => "#facc15",
            CarColor::Green => "#22c55e",
            CarColor::Orange => "#f97316",
            CarColor::Magenta => "#ec4899",
            CarColor::Purple => "#a855f7",
            CarColor::White => "#f8fafc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LobbyPhase {
    AwaitingHost,
    Lobby,
    Playing,
    PostGame,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerInfo {
    pub id: PlayerId,
    pub name: String,
    pub role: PlayerRole,
    pub connected: bool,
    pub seat: Option<u8>,
    pub car_color: CarColor,
}

/// Declarative pre-game option schema so the Host WASM UI renders settings
/// dynamically for any registered minigame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameOptionKind {
    IntRange {
        min: i32,
        max: i32,
        step: i32,
        default: i32,
        unit: String,
    },
    Bool {
        default: bool,
    },
    Choice {
        options: Vec<String>,
        default: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameOptionSpec {
    pub key: String,
    pub label: String,
    pub description: String,
    pub kind: GameOptionKind,
}

impl GameOptionSpec {
    pub fn default_value(&self) -> GameOptionValue {
        match &self.kind {
            GameOptionKind::IntRange { default, .. } => GameOptionValue::Int(*default),
            GameOptionKind::Bool { default } => GameOptionValue::Bool(*default),
            GameOptionKind::Choice { default, .. } => GameOptionValue::Choice(*default),
        }
    }

    pub fn validate(&self, value: &GameOptionValue) -> Result<(), String> {
        match (&self.kind, value) {
            (GameOptionKind::IntRange { min, max, step, .. }, GameOptionValue::Int(v)) => {
                if v < min || v > max {
                    return Err(format!(
                        "'{}' must be between {} and {}",
                        self.label, min, max
                    ));
                }
                if *step > 1 && (*v - *min) % *step != 0 {
                    return Err(format!("'{}' must align with step {}", self.label, step));
                }
                Ok(())
            }
            (GameOptionKind::Bool { .. }, GameOptionValue::Bool(_)) => Ok(()),
            (GameOptionKind::Choice { options, .. }, GameOptionValue::Choice(idx)) => {
                if (*idx as usize) < options.len() {
                    Ok(())
                } else {
                    Err(format!("'{}' choice out of range", self.label))
                }
            }
            _ => Err(format!("invalid value type for option '{}'", self.label)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameOptionValue {
    Int(i32),
    Bool(bool),
    Choice(u8),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MinigameMetadata {
    pub id: GameId,
    pub name: String,
    pub description: String,
    pub min_players: u8,
    pub max_players: u8,
    pub options: Vec<GameOptionSpec>,
    pub hud_hint: String,
}

/// Instructs the mobile WASM client which touch control surface to display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TouchLayoutSpec {
    LobbyOnly,
    AirHockeyPad {
        side: Side,
    },
    TopDownRacerPad {
        car_color: CarColor,
        time_trial: bool,
    },
    BattleshipPad {
        seat: u8,
        grid_size: u8,
    },
    /// Reserved for future turn-based grid games (Connect Four).
    GridTap {
        cols: u8,
        rows: u8,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbySnapshot {
    pub phase: LobbyPhase,
    pub players: Vec<PlayerInfo>,
    pub selected_game: GameId,
    pub available_games: Vec<MinigameMetadata>,
    pub current_options: BTreeMap<String, GameOptionValue>,
    pub invite_qr_visible: bool,
    pub host_id: Option<PlayerId>,
    pub can_start: bool,
    pub start_block_reason: Option<String>,
}

/// High-frequency Air Hockey touch-pad sample (normalized `[0.0..=1.0]` within
/// the player's half of the rink).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AirHockeyInput {
    pub seq: u32,
    pub x: f32,
    pub y: f32,
    pub touching: bool,
}

/// Multi-touch Top-Down Racer controller sample:
/// - `throttle` in `[-1.0..=1.0]` (>0 forward, <0 reverse, 0 coast/neutral)
/// - `steer` in `[-1.0..=1.0]` (-1 full left, +1 full right, 0 straight)
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TopDownRacerInput {
    pub seq: u32,
    pub throttle: f32,
    pub steer: f32,
}

/// Discrete grid tap input for future board/party games.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridTapInput {
    pub col: u8,
    pub row: u8,
}

pub const BATTLESHIP_GRID_SIZE: u8 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShipOrientation {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BattleshipInput {
    PlaceShip {
        ship_index: u8,
        col: u8,
        row: u8,
        orientation: ShipOrientation,
    },
    RemoveShip {
        ship_index: u8,
    },
    AutoPlace,
    ClearFleet,
    ConfirmReady,
    CancelReady,
    AimCell {
        col: u8,
        row: u8,
    },
    Fire {
        col: u8,
        row: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum GameInput {
    AirHockey(AirHockeyInput),
    TopDownRacer(TopDownRacerInput),
    Battleship(BattleshipInput),
    GridTap(GridTapInput),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchPhase {
    Countdown,
    Playing,
    GoalPause,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObstacleShape {
    Circle,
    Square,
    Triangle,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ObstacleSnapshot {
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub angle: f32,
    pub shape: ObstacleShape,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AirHockeyRenderState {
    pub puck_x: f32,
    pub puck_y: f32,
    pub puck_vx: f32,
    pub puck_vy: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub left_speed: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub right_speed: f32,
    pub obstacles: Vec<ObstacleSnapshot>,
    pub score_left: u8,
    pub score_right: u8,
    pub remaining_secs: f32,
    pub phase: MatchPhase,
    pub left_name: String,
    pub right_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AirHockeyHudState {
    pub score_left: u8,
    pub score_right: u8,
    pub remaining_secs: f32,
    pub phase: MatchPhase,
    pub left_name: String,
    pub right_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RacePhase {
    Countdown,
    Racing,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RacerCarSnapshot {
    pub player_id: PlayerId,
    pub name: String,
    pub color: CarColor,
    pub x: f32,
    pub y: f32,
    pub heading: f32,
    pub speed: f32,
    pub on_track: bool,
    pub lap: u8,
    pub finished: bool,
    pub finish_time_secs: Option<f32>,
    pub best_lap_secs: Option<f32>,
    pub placement: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopDownRacerRenderState {
    pub track_id: u8,
    pub total_laps: u8,
    pub time_trial: bool,
    pub phase: RacePhase,
    pub countdown_secs: f32,
    pub race_elapsed_secs: f32,
    pub cars: Vec<RacerCarSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RacerCarHudRow {
    pub player_id: PlayerId,
    pub name: String,
    pub color: CarColor,
    pub lap: u8,
    pub placement: u8,
    pub finished: bool,
    pub finish_time_secs: Option<f32>,
    pub best_lap_secs: Option<f32>,
    pub current_lap_secs: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopDownRacerHudState {
    pub track_name: String,
    pub total_laps: u8,
    pub time_trial: bool,
    pub phase: RacePhase,
    pub countdown_secs: f32,
    pub race_elapsed_secs: f32,
    pub cars: Vec<RacerCarHudRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublicCell {
    /// Fog of war water (may contain an unhit ship).
    Unknown,
    /// Shot that landed in open water.
    Miss,
    /// Auto-cleared water around a sunk ship when `no_touching` is enabled.
    Cleared,
    /// Confirmed hit on an afloat ship.
    Hit,
    /// Part of a fully sunk ship.
    Sunk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedShip {
    pub id: u8,
    pub length: u8,
    pub col: u8,
    pub row: u8,
    pub orientation: ShipOrientation,
    pub hits: u8,
    pub sunk: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BattleshipPhase {
    Placement,
    ReadyBanner,
    Battle,
    ShotResolve,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShotOutcome {
    Miss,
    Hit,
    Sunk { ship_length: u8 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BattleshipShotEvent {
    pub shooter_seat: u8,
    pub target_seat: u8,
    pub col: u8,
    pub row: u8,
    pub outcome: ShotOutcome,
    /// `0.0..=1.0` animation progress (`0.0..0.40` shell flight, `0.40..1.0` splash/explosion).
    pub anim_progress: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BattleshipPublicPlayer {
    pub name: String,
    pub is_ai: bool,
    pub ready: bool,
    pub ships_placed: u8,
    pub ships_total: u8,
    pub ships_remaining: u8,
    pub shots_fired: u16,
    pub hits_landed: u16,
    pub cells: Vec<PublicCell>,
    pub sunk_ships: Vec<PlacedShip>,
    /// Always empty during play; populated with all ships only when `phase == Finished`.
    pub revealed_ships: Vec<PlacedShip>,
    /// `(ship_length, is_sunk)` summary for the TV fleet status strip.
    pub fleet_status: Vec<(u8, bool)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BattleshipRenderState {
    pub phase: BattleshipPhase,
    pub grid_size: u8,
    pub no_touching: bool,
    pub bonus_shot: bool,
    pub vs_ai: bool,
    pub active_seat: u8,
    pub turn_number: u16,
    pub phase_elapsed_secs: f32,
    pub players: [BattleshipPublicPlayer; 2],
    pub aim_cell: Option<(u8, u8)>,
    pub last_shot: Option<BattleshipShotEvent>,
    pub status_banner: String,
    pub winner_seat: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BattleshipHudState {
    pub my_seat: u8,
    pub phase: BattleshipPhase,
    pub grid_size: u8,
    pub no_touching: bool,
    pub bonus_shot: bool,
    pub my_name: String,
    pub opponent_name: String,
    pub my_ready: bool,
    pub opponent_ready: bool,
    pub is_my_turn: bool,
    pub fleet_spec: Vec<u8>,
    pub my_ships: Vec<Option<PlacedShip>>,
    pub my_board_shots: Vec<PublicCell>,
    pub enemy_board: Vec<PublicCell>,
    pub enemy_sunk_ships: Vec<PlacedShip>,
    pub my_ships_remaining: u8,
    pub enemy_ships_remaining: u8,
    pub aim_cell: Option<(u8, u8)>,
    pub status_text: String,
    pub feedback_notice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GameHudSnapshot {
    AirHockey(AirHockeyHudState),
    TopDownRacer(TopDownRacerHudState),
    Battleship(Box<BattleshipHudState>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GameRenderSnapshot {
    AirHockey(AirHockeyRenderState),
    TopDownRacer(TopDownRacerRenderState),
    Battleship(Box<BattleshipRenderState>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchOutcome {
    pub winner_name: Option<String>,
    pub summary: String,
}

/// Snapshot pushed to the `/tv` browser spectator view (and used by the native
/// DRM/KMS TV renderer).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TvViewSnapshot {
    pub engine_running: bool,
    pub lobby: LobbySnapshot,
    pub qr_url: Option<String>,
    pub qr_caption: Option<String>,
    pub game: Option<GameRenderSnapshot>,
    pub outcome: Option<MatchOutcome>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMessage {
    Hello {
        protocol_version: u16,
        token: String,
        reconnect_id: Option<String>,
    },
    SetName {
        name: String,
    },
    SetCarColor {
        color: CarColor,
    },
    SelectGame {
        game_id: GameId,
    },
    SetOption {
        key: String,
        value: GameOptionValue,
    },
    ToggleInviteQr {
        visible: bool,
    },
    StartGame,
    ReturnToLobby,
    /// Host-only command to stop the game engine & turn off HDMI display (0% CPU standby).
    StopEngine,
    GameInput(GameInput),
    Ping {
        client_time_ms: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMessage {
    Welcome {
        player_id: PlayerId,
        role: PlayerRole,
        reconnect_id: String,
        needs_name: bool,
        layout: TouchLayoutSpec,
    },
    LobbyUpdate(LobbySnapshot),
    GameStarted {
        game_id: GameId,
        layout: TouchLayoutSpec,
        hud_hint: String,
    },
    GameHudUpdate(GameHudSnapshot),
    MatchEnded(MatchOutcome),
    Pong {
        client_time_ms: u32,
        server_time_ms: u32,
    },
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn air_hockey_input_roundtrip_and_compact_size() {
        let msg = ClientMessage::GameInput(GameInput::AirHockey(AirHockeyInput {
            seq: 42,
            x: 0.75,
            y: 0.25,
            touching: true,
        }));
        let bytes = encode(&msg).expect("encode should succeed");
        assert!(
            bytes.len() <= 24,
            "expected compact binary payload <= 24 bytes, got {} bytes",
            bytes.len()
        );
        let decoded: ClientMessage = decode(&bytes).expect("decode should succeed");
        assert_eq!(msg, decoded);
    }

    #[test]
    fn top_down_racer_input_roundtrip_and_compact_size() {
        let msg = ClientMessage::GameInput(GameInput::TopDownRacer(TopDownRacerInput {
            seq: 99,
            throttle: 0.85,
            steer: -0.4,
        }));
        let bytes = encode(&msg).expect("encode should succeed");
        assert!(
            bytes.len() <= 24,
            "expected compact binary payload <= 24 bytes, got {} bytes",
            bytes.len()
        );
        let decoded: ClientMessage = decode(&bytes).expect("decode should succeed");
        assert_eq!(msg, decoded);
    }

    #[test]
    fn battleship_input_roundtrip_and_compact_size() {
        let msg = ClientMessage::GameInput(GameInput::Battleship(BattleshipInput::PlaceShip {
            ship_index: 2,
            col: 4,
            row: 7,
            orientation: ShipOrientation::Vertical,
        }));
        let bytes = encode(&msg).expect("encode should succeed");
        assert!(
            bytes.len() <= 20,
            "expected compact binary payload <= 20 bytes, got {} bytes",
            bytes.len()
        );
        let decoded: ClientMessage = decode(&bytes).expect("decode should succeed");
        assert_eq!(msg, decoded);

        let fire_msg = ClientMessage::GameInput(GameInput::Battleship(BattleshipInput::Fire {
            col: 9,
            row: 0,
        }));
        let fire_bytes = encode(&fire_msg).expect("encode fire should succeed");
        assert!(fire_bytes.len() <= 16);
        assert_eq!(fire_msg, decode::<ClientMessage>(&fire_bytes).unwrap());
    }

    #[test]
    fn option_spec_validation_enforces_range_and_step() {
        let spec = GameOptionSpec {
            key: "match_duration_secs".into(),
            label: "Match Duration".into(),
            description: "Length of match".into(),
            kind: GameOptionKind::IntRange {
                min: 30,
                max: 600,
                step: 30,
                default: 120,
                unit: "s".into(),
            },
        };
        assert!(spec.validate(&GameOptionValue::Int(120)).is_ok());
        assert!(spec.validate(&GameOptionValue::Int(15)).is_err());
        assert!(spec.validate(&GameOptionValue::Int(45)).is_err());
        assert!(spec.validate(&GameOptionValue::Bool(true)).is_err());
    }
}
