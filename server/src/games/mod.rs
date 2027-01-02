pub mod air_hockey;
pub mod battleship;
pub mod top_down_racer;

use protocol::{
    CarColor, GameHudSnapshot, GameId, GameInput, GameOptionSpec, GameOptionValue,
    GameRenderSnapshot, MatchOutcome, MinigameMetadata, ObstacleShape, PlayerId, Side,
    TouchLayoutSpec,
};
use std::collections::BTreeMap;

/// Lock-free commands emitted from the 120 Hz simulation loop to the real-time
/// audio synthesis thread. Kept `Copy` so zero heap allocations occur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioCommand {
    /// Velocity-scaled metallic puck-to-mallet impact (`intensity` in `0.0..=1.0`).
    PuckMalletImpact { intensity: f32, pan: f32 },
    /// Velocity-scaled puck-to-rail clack.
    PuckRailImpact { intensity: f32, pan: f32 },
    /// Velocity-scaled hollow steel goal-post clang ("off the iron!").
    PuckPostImpact { intensity: f32, pan: f32 },
    /// Velocity-scaled shape-specific puck-to-moving-obstacle deflection.
    PuckObstacleImpact {
        intensity: f32,
        pan: f32,
        shape: ObstacleShape,
    },
    /// Goal horn / crowd swell / fanfare cue.
    GoalScored { side: Side },
    /// Faceoff puck-drop clink when match starts or resumes after goal pause.
    PuckDrop,
    /// Final-10-seconds Air Hockey countdown pip (`urgent == true` for 3, 2, 1).
    CountdownTick { urgent: bool },
    /// Authentic hockey arena end-of-period buzzer.
    AirHockeyBuzzer,
    /// Match completion chime.
    MatchEnded,
    /// Continuous speed update driving lightsaber-like mallet filter sweeps.
    MalletMotion { left_speed: f32, right_speed: f32 },
    /// Continuous spatial stereo air-table puck glide swoosh.
    PuckGlide { speed: f32, pan: f32 },
    /// Racing countdown tone (`final_go == true` plays the higher GO tone).
    CountdownBeep { final_go: bool },
    /// Car-to-car arcade bump thud.
    CarBump { intensity: f32, pan: f32 },
    /// Lap completion chime (`final_lap == true` for checkered flag / final lap).
    LapCompleted { final_lap: bool },
    /// Continuous racing engine hum & off-track gravel texture.
    EngineHum { total_speed: f32, off_track: f32 },
    /// Naval cannon launch boom.
    CannonFire { pan: f32 },
    /// Water splash when a Battleship shot misses.
    WaterSplash { pan: f32 },
    /// Explosive hull impact on a Battleship hit.
    ShipHit { pan: f32 },
    /// Dramatic sinking explosion & naval horn when a ship goes down.
    ShipSunk { pan: f32 },
    /// Crisp sonar click when placing/locking Battleship fleet.
    PlacementClick,
    /// Silence continuous generators (e.g. when returning to lobby).
    SilenceContinuous,
}

#[derive(Debug, Clone)]
pub struct PlayerSlot {
    pub id: PlayerId,
    pub name: String,
    pub seat: u8,
    pub car_color: CarColor,
}

#[derive(Debug, Default)]
pub struct GameTickOutput {
    pub audio_commands: Vec<AudioCommand>,
    pub finished: Option<MatchOutcome>,
}

/// Core platform extensibility contract for CouchDeck minigames.
///
/// Air Hockey implements this for real-time 120 Hz continuous touch control;
/// future turn-based/party games (Connect Four / Vier gewinnt, Battleship /
/// Schiffe versenken) plug into the exact same trait using
/// `TouchLayoutSpec::GridTap`, `option_schema()`, and event-driven state updates.
pub trait Minigame: Send {
    fn metadata(&self) -> MinigameMetadata;
    fn option_schema(&self) -> Vec<GameOptionSpec>;
    fn validate_options(&self, opts: &BTreeMap<String, GameOptionValue>) -> Result<(), String>;
    fn layout_for_seat(&self, seat: u8) -> TouchLayoutSpec;
    fn start(
        &mut self,
        players: &[PlayerSlot],
        opts: &BTreeMap<String, GameOptionValue>,
    ) -> Result<(), String>;
    fn handle_input(&mut self, player_id: PlayerId, input: GameInput);
    fn tick(&mut self, dt_secs: f32) -> GameTickOutput;
    fn hud_snapshot(&self) -> GameHudSnapshot;
    /// Per-player private HUD snapshot hook (used by imperfect-information games like Battleship).
    fn hud_snapshot_for_player(&self, _player_id: PlayerId) -> GameHudSnapshot {
        self.hud_snapshot()
    }
    fn render_snapshot(&self) -> GameRenderSnapshot;
    fn is_finished(&self) -> Option<MatchOutcome>;
}

pub struct GameRegistry;

impl GameRegistry {
    pub fn available_games() -> Vec<MinigameMetadata> {
        vec![
            air_hockey::AirHockeyGame::metadata_static(),
            top_down_racer::TopDownRacerGame::metadata_static(),
            battleship::BattleshipGame::metadata_static(),
        ]
    }

    pub fn metadata(id: GameId) -> MinigameMetadata {
        match id {
            GameId::AirHockey => air_hockey::AirHockeyGame::metadata_static(),
            GameId::TopDownRacer => top_down_racer::TopDownRacerGame::metadata_static(),
            GameId::Battleship => battleship::BattleshipGame::metadata_static(),
        }
    }

    pub fn default_options(id: GameId) -> BTreeMap<String, GameOptionValue> {
        Self::metadata(id)
            .options
            .into_iter()
            .map(|spec| (spec.key.clone(), spec.default_value()))
            .collect()
    }

    pub fn create(id: GameId) -> Box<dyn Minigame> {
        match id {
            GameId::AirHockey => Box::new(air_hockey::AirHockeyGame::new()),
            GameId::TopDownRacer => Box::new(top_down_racer::TopDownRacerGame::new()),
            GameId::Battleship => Box::new(battleship::BattleshipGame::new()),
        }
    }
}
