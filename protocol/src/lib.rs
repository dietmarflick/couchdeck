pub mod tracks;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

/// Wire protocol version checked during WebSocket handshake.
pub const PROTOCOL_VERSION: u16 = 5;

/// Overscan safe-area inset margins in tenths of a percent (`0..=150` -> `0.0%..=15.0%`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCalibration {
    pub left_tenths: u16,
    pub right_tenths: u16,
    pub top_tenths: u16,
    pub bottom_tenths: u16,
}

impl DisplayCalibration {
    pub const MAX_TENTHS: u16 = 150;

    pub fn clamped(self) -> Self {
        Self {
            left_tenths: self.left_tenths.min(Self::MAX_TENTHS),
            right_tenths: self.right_tenths.min(Self::MAX_TENTHS),
            top_tenths: self.top_tenths.min(Self::MAX_TENTHS),
            bottom_tenths: self.bottom_tenths.min(Self::MAX_TENTHS),
        }
    }

    pub fn is_zero(self) -> bool {
        self.left_tenths == 0
            && self.right_tenths == 0
            && self.top_tenths == 0
            && self.bottom_tenths == 0
    }
}

/// Per-player Air Hockey touch control mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AirHockeyControlMode {
    #[default]
    Absolute,
    Relative,
}

pub const AIR_HOCKEY_MIN_SENSITIVITY: f32 = 0.5;
pub const AIR_HOCKEY_MAX_SENSITIVITY: f32 = 2.5;
pub const AIR_HOCKEY_DEFAULT_SENSITIVITY: f32 = 1.2;

/// Normalized `[0.0..=1.0]` spawn coordinates matching `AirHockeyGame`'s mallet home.
pub fn air_hockey_home_norm(side: Side) -> (f32, f32) {
    match side {
        Side::Left => (0.3248, 0.5),
        Side::Right => (0.6752, 0.5),
    }
}

/// Maps raw touch coordinate `[0.0..=1.0]` to normalized mallet position `[0.0..=1.0]`
/// in Absolute mode.
/// - `sensitivity >= 1.0`: shrinks active touch region around center for faster reach.
/// - `sensitivity < 1.0`: applies a smooth center-precision power curve while keeping
///   both `0.0` and `1.0` rink edges 100% reachable.
pub fn map_air_hockey_absolute(raw_norm: f32, sensitivity: f32) -> f32 {
    let s = sensitivity.clamp(AIR_HOCKEY_MIN_SENSITIVITY, AIR_HOCKEY_MAX_SENSITIVITY);
    let raw = raw_norm.clamp(0.0, 1.0);
    if s >= 1.0 {
        (0.5 + (raw - 0.5) * s).clamp(0.0, 1.0)
    } else {
        let t = ((raw - 0.5) * 2.0).clamp(-1.0, 1.0);
        let curved = t.signum() * t.abs().powf(1.0 / s);
        (0.5 + 0.5 * curved).clamp(0.0, 1.0)
    }
}

/// Applies an isotropic trackpad-style relative pointer delta in CSS pixels to
/// the mallet's current normalized `[0.0..=1.0]` position.
pub fn apply_air_hockey_relative(
    curr: (f32, f32),
    dx_px: f32,
    dy_px: f32,
    pad_w: f32,
    pad_h: f32,
    sensitivity: f32,
) -> (f32, f32) {
    let s = sensitivity.clamp(AIR_HOCKEY_MIN_SENSITIVITY, AIR_HOCKEY_MAX_SENSITIVITY);
    let ref_span = pad_w.min(pad_h).max(1.0) * 0.75;
    let nx = (curr.0 + (dx_px / ref_span) * s).clamp(0.0, 1.0);
    let ny = (curr.1 + (dy_px / ref_span) * s).clamp(0.0, 1.0);
    (nx, ny)
}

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
    pub calibration: DisplayCalibration,
    pub calibrating: bool,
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
    pub hit_flash: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AirHockeyImpactKind {
    Mallet,
    Rail,
    GoalPost,
    Obstacle,
    Goal,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AirHockeyImpactEffect {
    pub x: f32,
    pub y: f32,
    pub nx: f32,
    pub ny: f32,
    pub age: f32,
    pub max_age: f32,
    pub intensity: f32,
    pub kind: AirHockeyImpactKind,
    pub color_side: Option<Side>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AirHockeyRenderState {
    pub puck_x: f32,
    pub puck_y: f32,
    pub puck_vx: f32,
    pub puck_vy: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub left_vx: f32,
    pub left_vy: f32,
    pub left_speed: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub right_vx: f32,
    pub right_vy: f32,
    pub right_speed: f32,
    pub obstacles: Vec<ObstacleSnapshot>,
    pub puck_trail: Vec<(f32, f32)>,
    pub impacts: Vec<AirHockeyImpactEffect>,
    pub shake_intensity: f32,
    pub goal_flash_side: Option<Side>,
    pub goal_flash_progress: f32,
    pub last_hit_side: Option<Side>,
    pub match_elapsed_secs: f32,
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
    pub calibration: DisplayCalibration,
    pub calibrating: bool,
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
    AbortGame,
    ReturnToLobby,
    SetCalibrationMode {
        active: bool,
    },
    SetDisplayCalibration(DisplayCalibration),
    /// Command to stop the game engine & turn off HDMI display (0% CPU standby).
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
    GameAborted {
        by_name: String,
    },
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

    #[test]
    fn abort_and_calibration_messages_roundtrip() {
        let abort_bytes = encode(&ClientMessage::AbortGame).unwrap();
        assert_eq!(
            decode::<ClientMessage>(&abort_bytes).unwrap(),
            ClientMessage::AbortGame
        );

        let cal = DisplayCalibration {
            left_tenths: 35,
            right_tenths: 25,
            top_tenths: 40,
            bottom_tenths: 20,
        };
        let cal_msg = ClientMessage::SetDisplayCalibration(cal);
        assert_eq!(
            decode::<ClientMessage>(&encode(&cal_msg).unwrap()).unwrap(),
            cal_msg
        );

        let clamped = DisplayCalibration {
            left_tenths: 500,
            right_tenths: 10,
            top_tenths: 200,
            bottom_tenths: 0,
        }
        .clamped();
        assert_eq!(clamped.left_tenths, DisplayCalibration::MAX_TENTHS);
        assert_eq!(clamped.right_tenths, 10);
        assert_eq!(clamped.top_tenths, DisplayCalibration::MAX_TENTHS);
        assert_eq!(clamped.bottom_tenths, 0);

        let srv = ServerMessage::GameAborted {
            by_name: "Alex".into(),
        };
        assert_eq!(
            decode::<ServerMessage>(&encode(&srv).unwrap()).unwrap(),
            srv
        );
    }

    #[test]
    fn air_hockey_absolute_mapping_reaches_edges_across_all_sensitivities() {
        for sens in [0.5_f32, 0.7, 1.0, 1.25, 2.0, 2.5] {
            assert!(
                (map_air_hockey_absolute(0.0, sens) - 0.0).abs() < 1e-5,
                "sens={} should reach 0.0 edge",
                sens
            );
            assert!(
                (map_air_hockey_absolute(0.5, sens) - 0.5).abs() < 1e-5,
                "sens={} should preserve center",
                sens
            );
            assert!(
                (map_air_hockey_absolute(1.0, sens) - 1.0).abs() < 1e-5,
                "sens={} should reach 1.0 edge",
                sens
            );
        }
        // Lower sensitivity gives finer movement near center than 1.0
        assert!(
            (map_air_hockey_absolute(0.6, 0.5) - 0.5) < (map_air_hockey_absolute(0.6, 1.0) - 0.5)
        );
        // Higher sensitivity gives faster movement near center than 1.0
        assert!(
            (map_air_hockey_absolute(0.6, 1.8) - 0.5) > (map_air_hockey_absolute(0.6, 1.0) - 0.5)
        );
    }

    #[test]
    fn air_hockey_relative_mapping_is_isotropic_and_clamped() {
        // Portrait phone (400 x 800): equal pixel deltas in X and Y produce equal normalized deltas
        let start = air_hockey_home_norm(Side::Left);
        let moved = apply_air_hockey_relative(start, 60.0, 60.0, 400.0, 800.0, 1.0);
        let dx = moved.0 - start.0;
        let dy = moved.1 - start.1;
        assert!(
            (dx - dy).abs() < 1e-5,
            "expected isotropic delta: {} vs {}",
            dx,
            dy
        );
        assert!(
            (dx - 0.2).abs() < 1e-5,
            "60 / (400 * 0.75) = 0.2, got {}",
            dx
        );

        // High sensitivity scales delta and clamps cleanly to [0, 1]
        let clamped_hi = apply_air_hockey_relative((0.9, 0.9), 300.0, 300.0, 400.0, 800.0, 2.0);
        assert_eq!(clamped_hi, (1.0, 1.0));
        let clamped_lo = apply_air_hockey_relative((0.1, 0.1), -300.0, -300.0, 400.0, 800.0, 2.0);
        assert_eq!(clamped_lo, (0.0, 0.0));
    }
}
