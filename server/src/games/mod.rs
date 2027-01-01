pub mod air_hockey;

use protocol::{
    GameHudSnapshot, GameId, GameInput, GameOptionSpec, GameOptionValue, GameRenderSnapshot,
    MatchOutcome, MinigameMetadata, PlayerId, Side, TouchLayoutSpec,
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
    /// Velocity-scaled puck-to-moving-obstacle metallic deflection.
    PuckObstacleImpact { intensity: f32, pan: f32 },
    /// Goal horn / chime cue.
    GoalScored { side: Side },
    /// Match completion chime.
    MatchEnded,
    /// Continuous speed update driving lightsaber-like mallet filter sweeps.
    MalletMotion { left_speed: f32, right_speed: f32 },
    /// Silence continuous generators (e.g. when returning to lobby).
    SilenceContinuous,
}

#[derive(Debug, Clone)]
pub struct PlayerSlot {
    pub id: PlayerId,
    pub name: String,
    pub seat: u8,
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
    fn render_snapshot(&self) -> GameRenderSnapshot;
    fn is_finished(&self) -> Option<MatchOutcome>;
}

pub struct GameRegistry;

impl GameRegistry {
    pub fn available_games() -> Vec<MinigameMetadata> {
        vec![air_hockey::AirHockeyGame::metadata_static()]
    }

    pub fn metadata(id: GameId) -> MinigameMetadata {
        match id {
            GameId::AirHockey => air_hockey::AirHockeyGame::metadata_static(),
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
        }
    }
}
