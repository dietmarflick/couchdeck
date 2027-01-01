use crate::games::{AudioCommand, GameTickOutput, Minigame, PlayerSlot};
use protocol::{
    BattleshipHudState, BattleshipInput, BattleshipPhase, BattleshipPublicPlayer,
    BattleshipRenderState, BattleshipShotEvent, GameHudSnapshot, GameId, GameInput, GameOptionKind,
    GameOptionSpec, GameOptionValue, GameRenderSnapshot, MatchOutcome, MinigameMetadata,
    PlacedShip, PlayerId, PublicCell, ShipOrientation, ShotOutcome, TouchLayoutSpec,
    BATTLESHIP_GRID_SIZE,
};
use rand::rngs::StdRng;
use rand::seq::{IndexedRandom, SliceRandom};
use rand::{Rng, SeedableRng};
use std::collections::BTreeMap;

pub const OPT_FLEET_PRESET: &str = "fleet_preset";
pub const OPT_NO_TOUCHING: &str = "no_touching";
pub const OPT_BONUS_SHOT: &str = "bonus_shot";

const GRID: usize = BATTLESHIP_GRID_SIZE as usize;
const GRID_CELLS: usize = GRID * GRID;

const READY_BANNER_SECS: f32 = 1.4;
const SHOT_IMPACT_SECS: f32 = 0.36;
const SHOT_RESOLVE_NORMAL_SECS: f32 = 0.90;
const SHOT_RESOLVE_SUNK_SECS: f32 = 1.35;
const FINISHED_REVEAL_SECS: f32 = 4.0;
const AI_AIM_DELAY_SECS: f32 = 0.45;
const AI_FIRE_DELAY_SECS: f32 = 1.00;

const CLASSIC_FLEET: &[u8] = &[5, 4, 3, 3, 2];
const GERMAN_FLEET: &[u8] = &[5, 4, 4, 3, 3, 3, 2, 2, 2, 2];

#[derive(Debug, Clone)]
struct PlayerBoardState {
    player_id: Option<PlayerId>,
    name: String,
    is_ai: bool,
    ready: bool,
    ships: Vec<Option<PlacedShip>>,
    /// Fog-of-war cells representing shots taken BY THE OPPONENT against this player.
    public_cells: Vec<PublicCell>,
    shots_fired: u16,
    hits_landed: u16,
    feedback_notice: Option<String>,
}

impl PlayerBoardState {
    fn new(player_id: Option<PlayerId>, name: String, is_ai: bool, fleet_len: usize) -> Self {
        Self {
            player_id,
            name,
            is_ai,
            ready: false,
            ships: vec![None; fleet_len],
            public_cells: vec![PublicCell::Unknown; GRID_CELLS],
            shots_fired: 0,
            hits_landed: 0,
            feedback_notice: None,
        }
    }

    fn ships_placed(&self) -> u8 {
        self.ships.iter().filter(|s| s.is_some()).count() as u8
    }

    fn all_placed(&self) -> bool {
        self.ships.iter().all(|s| s.is_some())
    }

    fn ships_remaining(&self) -> u8 {
        self.ships
            .iter()
            .filter(|s| matches!(s, Some(ship) if !ship.sunk))
            .count() as u8
    }

    fn sunk_ships(&self) -> Vec<PlacedShip> {
        self.ships
            .iter()
            .filter_map(|s| s.filter(|ship| ship.sunk))
            .collect()
    }

    fn all_ships(&self) -> Vec<PlacedShip> {
        self.ships.iter().filter_map(|s| *s).collect()
    }

    fn fleet_status(&self, fleet_spec: &[u8]) -> Vec<(u8, bool)> {
        fleet_spec
            .iter()
            .enumerate()
            .map(|(i, &len)| {
                let sunk = self
                    .ships
                    .get(i)
                    .and_then(|s| *s)
                    .map(|ship| ship.sunk)
                    .unwrap_or(false);
                (len, sunk)
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct PendingShot {
    shooter_seat: u8,
    target_seat: u8,
    col: u8,
    row: u8,
    hit_ship_idx: Option<usize>,
    outcome: ShotOutcome,
    impact_applied: bool,
    total_duration: f32,
}

pub struct BattleshipGame {
    fleet_spec: Vec<u8>,
    no_touching: bool,
    bonus_shot: bool,
    vs_ai: bool,
    phase: BattleshipPhase,
    phase_elapsed_secs: f32,
    active_seat: u8,
    turn_number: u16,
    players: [PlayerBoardState; 2],
    aim_cell: Option<(u8, u8)>,
    pending_shot: Option<PendingShot>,
    last_shot_event: Option<BattleshipShotEvent>,
    status_banner: String,
    winner_seat: Option<u8>,
    final_outcome: Option<MatchOutcome>,
    ai_think_timer: f32,
    ai_planned_target: Option<(u8, u8)>,
    pending_audio: Vec<AudioCommand>,
    rng: StdRng,
}

impl Default for BattleshipGame {
    fn default() -> Self {
        Self::new()
    }
}

impl BattleshipGame {
    pub fn new() -> Self {
        let mut entropy = rand::rng();
        let seed: u64 = entropy.random();
        Self::with_seed(seed)
    }

    pub fn with_seed(seed: u64) -> Self {
        let fleet_spec = CLASSIC_FLEET.to_vec();
        let n = fleet_spec.len();
        Self {
            fleet_spec,
            no_touching: true,
            bonus_shot: true,
            vs_ai: true,
            phase: BattleshipPhase::Placement,
            phase_elapsed_secs: 0.0,
            active_seat: 0,
            turn_number: 0,
            players: [
                PlayerBoardState::new(None, "Player 1".into(), false, n),
                PlayerBoardState::new(None, "Admiral Bot".into(), true, n),
            ],
            aim_cell: None,
            pending_shot: None,
            last_shot_event: None,
            status_banner: "DEPLOY YOUR FLEETS".into(),
            winner_seat: None,
            final_outcome: None,
            ai_think_timer: 0.0,
            ai_planned_target: None,
            pending_audio: Vec::new(),
            rng: StdRng::seed_from_u64(seed),
        }
    }

    pub fn option_schema_static() -> Vec<GameOptionSpec> {
        vec![
            GameOptionSpec {
                key: OPT_FLEET_PRESET.into(),
                label: "Fleet".into(),
                description: "Classic 5-ship Hasbro or 10-ship German Schiffe versenken".into(),
                kind: GameOptionKind::Choice {
                    options: vec!["Classic (5 ships)".into(), "German (10 ships)".into()],
                    default: 0,
                },
            },
            GameOptionSpec {
                key: OPT_NO_TOUCHING.into(),
                label: "No Ship Touching".into(),
                description: "Ships need 1-cell water gap (incl. corners); auto-clears on sink"
                    .into(),
                kind: GameOptionKind::Bool { default: true },
            },
            GameOptionSpec {
                key: OPT_BONUS_SHOT.into(),
                label: "Bonus Shot on Hit".into(),
                description: "Scoring a hit grants another shot immediately".into(),
                kind: GameOptionKind::Bool { default: true },
            },
        ]
    }

    pub fn metadata_static() -> MinigameMetadata {
        MinigameMetadata {
            id: GameId::Battleship,
            name: "Battleship".into(),
            description:
                "1-2 player tactical naval combat (Classic & German Schiffe versenken rules)."
                    .into(),
            min_players: 1,
            max_players: 2,
            options: Self::option_schema_static(),
            hud_hint: "Deploy your fleet privately, then tap enemy radar & FIRE!".into(),
        }
    }

    fn seat_of(&self, player_id: PlayerId) -> Option<usize> {
        self.players
            .iter()
            .position(|p| p.player_id == Some(player_id))
    }

    fn handle_placement_input(&mut self, seat: usize, input: BattleshipInput) {
        match input {
            BattleshipInput::CancelReady => {
                if self.players[seat].ready {
                    self.players[seat].ready = false;
                    self.players[seat].feedback_notice = None;
                    self.pending_audio.push(AudioCommand::PlacementClick);
                }
                return;
            }
            _ if self.players[seat].ready => {
                self.players[seat].feedback_notice =
                    Some("Tap Edit Fleet to adjust your ships.".into());
                return;
            }
            _ => {}
        }

        match input {
            BattleshipInput::PlaceShip {
                ship_index,
                col,
                row,
                orientation,
            } => {
                let idx = ship_index as usize;
                let Some(&length) = self.fleet_spec.get(idx) else {
                    return;
                };
                match validate_ship_placement(
                    &self.players[seat].ships,
                    Some(idx),
                    col,
                    row,
                    orientation,
                    length,
                    self.no_touching,
                ) {
                    Ok(()) => {
                        self.players[seat].ships[idx] = Some(PlacedShip {
                            id: ship_index,
                            length,
                            col,
                            row,
                            orientation,
                            hits: 0,
                            sunk: false,
                        });
                        self.players[seat].feedback_notice = None;
                        self.pending_audio.push(AudioCommand::PlacementClick);
                    }
                    Err(reason) => {
                        self.players[seat].feedback_notice = Some(reason.into());
                    }
                }
            }
            BattleshipInput::RemoveShip { ship_index } => {
                let idx = ship_index as usize;
                if idx < self.players[seat].ships.len() {
                    self.players[seat].ships[idx] = None;
                    self.players[seat].feedback_notice = None;
                    self.pending_audio.push(AudioCommand::PlacementClick);
                }
            }
            BattleshipInput::AutoPlace => {
                if let Some(placed) =
                    auto_place_fleet(&self.fleet_spec, self.no_touching, &mut self.rng)
                {
                    self.players[seat].ships = placed.into_iter().map(Some).collect();
                    self.players[seat].feedback_notice = None;
                    self.pending_audio.push(AudioCommand::PlacementClick);
                }
            }
            BattleshipInput::ClearFleet => {
                self.players[seat].ships.fill(None);
                self.players[seat].feedback_notice = None;
                self.pending_audio.push(AudioCommand::PlacementClick);
            }
            BattleshipInput::ConfirmReady => {
                if !self.players[seat].all_placed() {
                    self.players[seat].feedback_notice =
                        Some("Place all ships before confirming Ready.".into());
                    return;
                }
                self.players[seat].ready = true;
                self.players[seat].feedback_notice = None;
                self.pending_audio.push(AudioCommand::PlacementClick);

                if self.players[0].ready && self.players[1].ready {
                    self.begin_ready_banner();
                }
            }
            _ => {}
        }
    }

    fn begin_ready_banner(&mut self) {
        self.phase = BattleshipPhase::ReadyBanner;
        self.phase_elapsed_secs = 0.0;
        self.active_seat = if self.vs_ai {
            0
        } else {
            self.rng.random_range(0..2) as u8
        };
        self.turn_number = 0;
        self.aim_cell = None;
        self.status_banner = "BATTLE STATIONS!".into();
        self.pending_audio
            .push(AudioCommand::CountdownBeep { final_go: true });
    }

    fn fire_shot(&mut self, shooter_seat: usize, col: u8, row: u8) -> bool {
        if self.phase != BattleshipPhase::Battle || shooter_seat != self.active_seat as usize {
            return false;
        }
        if col >= BATTLESHIP_GRID_SIZE || row >= BATTLESHIP_GRID_SIZE {
            return false;
        }
        let target_seat = 1 - shooter_seat;
        let cell_idx = (row as usize) * GRID + (col as usize);
        if self.players[target_seat].public_cells[cell_idx] != PublicCell::Unknown {
            self.players[shooter_seat].feedback_notice =
                Some("Already targeted or cleared water.".into());
            return false;
        }

        // Determine hit/sunk outcome (applied visually & audibly at shell impact)
        let mut hit_ship_idx = None;
        let mut outcome = ShotOutcome::Miss;
        for (idx, maybe_ship) in self.players[target_seat].ships.iter().enumerate() {
            if let Some(ship) = maybe_ship {
                if ship_contains(*ship, col, row) {
                    hit_ship_idx = Some(idx);
                    if ship.hits + 1 >= ship.length {
                        outcome = ShotOutcome::Sunk {
                            ship_length: ship.length,
                        };
                    } else {
                        outcome = ShotOutcome::Hit;
                    }
                    break;
                }
            }
        }

        let total_duration = match outcome {
            ShotOutcome::Sunk { .. } => SHOT_RESOLVE_SUNK_SECS,
            _ => SHOT_RESOLVE_NORMAL_SECS,
        };

        self.players[shooter_seat].feedback_notice = None;
        self.aim_cell = None;
        self.phase = BattleshipPhase::ShotResolve;
        self.phase_elapsed_secs = 0.0;
        self.pending_shot = Some(PendingShot {
            shooter_seat: shooter_seat as u8,
            target_seat: target_seat as u8,
            col,
            row,
            hit_ship_idx,
            outcome,
            impact_applied: false,
            total_duration,
        });
        self.last_shot_event = Some(BattleshipShotEvent {
            shooter_seat: shooter_seat as u8,
            target_seat: target_seat as u8,
            col,
            row,
            outcome,
            anim_progress: 0.0,
        });
        self.status_banner = format!(
            "{} FIRES AT {}!",
            self.players[shooter_seat].name.to_uppercase(),
            format_coord(col, row)
        );

        let shooter_pan = if shooter_seat == 0 { -0.45 } else { 0.45 };
        self.pending_audio
            .push(AudioCommand::CannonFire { pan: shooter_pan });
        true
    }

    fn apply_pending_impact(&mut self) {
        let Some(pending) = self.pending_shot.as_mut() else {
            return;
        };
        if pending.impact_applied {
            return;
        }
        pending.impact_applied = true;

        let shooter_seat = pending.shooter_seat as usize;
        let target_seat = pending.target_seat as usize;
        let col = pending.col;
        let row = pending.row;
        let hit_ship_idx = pending.hit_ship_idx;
        let cell_idx = (row as usize) * GRID + (col as usize);
        let target_pan = if target_seat == 0 { -0.45 } else { 0.45 };

        self.players[shooter_seat].shots_fired += 1;

        if let Some(ship_idx) = hit_ship_idx {
            self.players[shooter_seat].hits_landed += 1;
            let sunk_ship = {
                let ship = self.players[target_seat].ships[ship_idx]
                    .as_mut()
                    .expect("hit ship must exist");
                ship.hits += 1;
                if ship.hits >= ship.length {
                    ship.sunk = true;
                    Some(*ship)
                } else {
                    None
                }
            };

            if let Some(ship) = sunk_ship {
                for (sc, sr) in ship_cells(ship.col, ship.row, ship.orientation, ship.length)
                    .unwrap_or_default()
                {
                    self.players[target_seat].public_cells[(sr as usize) * GRID + (sc as usize)] =
                        PublicCell::Sunk;
                }
                if self.no_touching {
                    clear_neighbors_around_ship(&mut self.players[target_seat].public_cells, ship);
                }
                self.status_banner = format!("{} SUNK!", ship_class_name(ship.length));
                self.pending_audio
                    .push(AudioCommand::ShipSunk { pan: target_pan });
            } else {
                self.players[target_seat].public_cells[cell_idx] = PublicCell::Hit;
                self.status_banner = if self.bonus_shot {
                    "DIRECT HIT! BONUS SHOT!".into()
                } else {
                    "DIRECT HIT!".into()
                };
                self.pending_audio
                    .push(AudioCommand::ShipHit { pan: target_pan });
            }
        } else {
            self.players[target_seat].public_cells[cell_idx] = PublicCell::Miss;
            self.status_banner = "SPLASH - MISS!".into();
            self.pending_audio
                .push(AudioCommand::WaterSplash { pan: target_pan });
        }
    }

    fn finish_shot_resolution(&mut self) {
        let Some(pending) = self.pending_shot.take() else {
            return;
        };
        let shooter_seat = pending.shooter_seat as usize;
        let target_seat = pending.target_seat as usize;

        if self.players[target_seat].ships_remaining() == 0 {
            self.phase = BattleshipPhase::Finished;
            self.phase_elapsed_secs = 0.0;
            self.winner_seat = Some(pending.shooter_seat);
            self.status_banner =
                format!("{} WINS!", self.players[shooter_seat].name.to_uppercase());
            self.pending_audio.push(AudioCommand::MatchEnded);
            return;
        }

        let keep_turn = self.bonus_shot
            && matches!(pending.outcome, ShotOutcome::Hit | ShotOutcome::Sunk { .. });

        self.active_seat = if keep_turn {
            pending.shooter_seat
        } else {
            pending.target_seat
        };
        self.turn_number += 1;
        self.phase = BattleshipPhase::Battle;
        self.phase_elapsed_secs = 0.0;
        self.ai_think_timer = 0.0;
        self.ai_planned_target = None;
        self.aim_cell = None;

        let active_name = self.players[self.active_seat as usize].name.to_uppercase();
        self.status_banner = if keep_turn {
            format!("{} - BONUS SHOT!", active_name)
        } else {
            format!("{}'S TURN", active_name)
        };
    }

    /// Non-cheating Hunt + Target + Probability-Density AI ("Admiral Bot").
    /// Reads ONLY public fog-of-war cells and remaining unsunk ship lengths of Player 0.
    fn choose_ai_target(&mut self) -> (u8, u8) {
        let public_cells = &self.players[0].public_cells;
        let remaining_lengths: Vec<u8> = self.players[0]
            .fleet_status(&self.fleet_spec)
            .into_iter()
            .filter_map(|(len, sunk)| (!sunk).then_some(len))
            .collect();
        let min_len = remaining_lengths.iter().copied().min().unwrap_or(2);

        // 1. Collect all unsunk Hit cells
        let mut unsunk_hits = Vec::new();
        for r in 0..GRID {
            for c in 0..GRID {
                if public_cells[r * GRID + c] == PublicCell::Hit {
                    unsunk_hits.push((c as i32, r as i32));
                }
            }
        }

        // 2. Target Mode: finish damaged ship(s)
        if !unsunk_hits.is_empty() {
            let mut line_candidates = Vec::new();
            let mut ortho_candidates = Vec::new();

            for &(hc, hr) in &unsunk_hits {
                let has_horiz_neighbor = unsunk_hits
                    .iter()
                    .any(|&(oc, or)| or == hr && (oc - hc).abs() == 1);
                let has_vert_neighbor = unsunk_hits
                    .iter()
                    .any(|&(oc, or)| oc == hc && (or - hr).abs() == 1);

                for (dc, dr) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let nc = hc + dc;
                    let nr = hr + dr;
                    if nc < 0 || nr < 0 || nc >= GRID as i32 || nr >= GRID as i32 {
                        continue;
                    }
                    let idx = (nr as usize) * GRID + (nc as usize);
                    if public_cells[idx] != PublicCell::Unknown {
                        continue;
                    }
                    let cand = (nc as u8, nr as u8);
                    if (dc != 0 && has_horiz_neighbor) || (dr != 0 && has_vert_neighbor) {
                        if !line_candidates.contains(&cand) {
                            line_candidates.push(cand);
                        }
                    } else if !ortho_candidates.contains(&cand) {
                        ortho_candidates.push(cand);
                    }
                }
            }

            if !line_candidates.is_empty() {
                return *line_candidates
                    .choose(&mut self.rng)
                    .expect("non-empty line candidates");
            }
            if !ortho_candidates.is_empty() {
                // Prefer orthogonal neighbors with more open room along that axis
                let best_score = ortho_candidates
                    .iter()
                    .map(|&(c, r)| {
                        axis_open_span(public_cells, c, r, true).max(axis_open_span(
                            public_cells,
                            c,
                            r,
                            false,
                        ))
                    })
                    .max()
                    .unwrap_or(0);
                let top: Vec<(u8, u8)> = ortho_candidates
                    .into_iter()
                    .filter(|&(c, r)| {
                        axis_open_span(public_cells, c, r, true).max(axis_open_span(
                            public_cells,
                            c,
                            r,
                            false,
                        )) == best_score
                    })
                    .collect();
                return *top.choose(&mut self.rng).expect("non-empty ortho");
            }
        }

        // 3. Hunt Mode: placement-density heatmap over remaining ship lengths
        let mut heat = [0u32; GRID_CELLS];
        for &len in &remaining_lengths {
            let l = len as usize;
            // Horizontal placements
            for r in 0..GRID {
                for c in 0..=(GRID - l) {
                    if (0..l).all(|k| {
                        let cell = public_cells[r * GRID + (c + k)];
                        cell == PublicCell::Unknown || cell == PublicCell::Hit
                    }) {
                        for k in 0..l {
                            let idx = r * GRID + (c + k);
                            if public_cells[idx] == PublicCell::Unknown {
                                heat[idx] += 1;
                            }
                        }
                    }
                }
            }
            // Vertical placements
            for r in 0..=(GRID - l) {
                for c in 0..GRID {
                    if (0..l).all(|k| {
                        let cell = public_cells[(r + k) * GRID + c];
                        cell == PublicCell::Unknown || cell == PublicCell::Hit
                    }) {
                        for k in 0..l {
                            let idx = (r + k) * GRID + c;
                            if public_cells[idx] == PublicCell::Unknown {
                                heat[idx] += 1;
                            }
                        }
                    }
                }
            }
        }

        // Slight checkerboard parity bonus based on smallest remaining ship
        let mut best_weight = 0u32;
        let mut candidates = Vec::new();
        for r in 0..GRID {
            for c in 0..GRID {
                let idx = r * GRID + c;
                if public_cells[idx] != PublicCell::Unknown {
                    continue;
                }
                let parity_bonus = if (r + c) % (min_len.max(2) as usize) == 0 {
                    2
                } else {
                    0
                };
                let w = heat[idx] * 4 + parity_bonus + 1;
                if w > best_weight {
                    best_weight = w;
                    candidates.clear();
                    candidates.push((c as u8, r as u8));
                } else if w == best_weight {
                    candidates.push((c as u8, r as u8));
                }
            }
        }

        if let Some(&pick) = candidates.choose(&mut self.rng) {
            return pick;
        }

        // Ultimate fallback: first Unknown cell
        for r in 0..GRID {
            for c in 0..GRID {
                if public_cells[r * GRID + c] == PublicCell::Unknown {
                    return (c as u8, r as u8);
                }
            }
        }
        (0, 0)
    }

    fn build_outcome(&self) -> MatchOutcome {
        let winner_seat = self.winner_seat.unwrap_or(0) as usize;
        let winner = &self.players[winner_seat];
        let acc = if winner.shots_fired > 0 {
            ((winner.hits_landed as f32 / winner.shots_fired as f32) * 100.0).round() as u32
        } else {
            0
        };
        MatchOutcome {
            winner_name: Some(winner.name.clone()),
            summary: format!(
                "{} wins! ({} shots, {}% accuracy)",
                winner.name, winner.shots_fired, acc
            ),
        }
    }

    fn hud_for_seat(&self, seat: usize) -> BattleshipHudState {
        let me = &self.players[seat];
        let opp = &self.players[1 - seat];
        let is_my_turn = self.phase == BattleshipPhase::Battle && self.active_seat as usize == seat;

        let status_text = match self.phase {
            BattleshipPhase::Placement => {
                if me.ready {
                    format!("Fleet locked! Waiting for {}...", opp.name)
                } else {
                    format!(
                        "Deploy your fleet ({}/{})",
                        me.ships_placed(),
                        self.fleet_spec.len()
                    )
                }
            }
            BattleshipPhase::ReadyBanner => "BATTLE STATIONS!".into(),
            BattleshipPhase::Battle => {
                if is_my_turn {
                    "YOUR TURN — Tap radar & FIRE!".into()
                } else {
                    format!("{}'s turn...", opp.name)
                }
            }
            BattleshipPhase::ShotResolve => self.status_banner.clone(),
            BattleshipPhase::Finished => self.status_banner.clone(),
        };

        BattleshipHudState {
            my_seat: seat as u8,
            phase: self.phase,
            grid_size: BATTLESHIP_GRID_SIZE,
            no_touching: self.no_touching,
            bonus_shot: self.bonus_shot,
            my_name: me.name.clone(),
            opponent_name: opp.name.clone(),
            my_ready: me.ready,
            opponent_ready: opp.ready,
            is_my_turn,
            fleet_spec: self.fleet_spec.clone(),
            my_ships: me.ships.clone(),
            my_board_shots: me.public_cells.clone(),
            enemy_board: opp.public_cells.clone(),
            enemy_sunk_ships: opp.sunk_ships(),
            my_ships_remaining: me.ships_remaining(),
            enemy_ships_remaining: opp.ships_remaining(),
            aim_cell: if is_my_turn { self.aim_cell } else { None },
            status_text,
            feedback_notice: me.feedback_notice.clone(),
        }
    }
}

impl Minigame for BattleshipGame {
    fn metadata(&self) -> MinigameMetadata {
        Self::metadata_static()
    }

    fn option_schema(&self) -> Vec<GameOptionSpec> {
        Self::option_schema_static()
    }

    fn validate_options(&self, opts: &BTreeMap<String, GameOptionValue>) -> Result<(), String> {
        for spec in self.option_schema() {
            if let Some(val) = opts.get(&spec.key) {
                spec.validate(val)?;
            }
        }
        Ok(())
    }

    fn layout_for_seat(&self, seat: u8) -> TouchLayoutSpec {
        TouchLayoutSpec::BattleshipPad {
            seat: seat.min(1),
            grid_size: BATTLESHIP_GRID_SIZE,
        }
    }

    fn start(
        &mut self,
        players: &[PlayerSlot],
        opts: &BTreeMap<String, GameOptionValue>,
    ) -> Result<(), String> {
        if players.is_empty() || players.len() > 2 {
            return Err("Battleship requires 1 or 2 players.".into());
        }
        self.validate_options(opts)?;

        let preset = match opts.get(OPT_FLEET_PRESET) {
            Some(GameOptionValue::Choice(v)) => *v,
            _ => 0,
        };
        self.fleet_spec = if preset == 1 {
            GERMAN_FLEET.to_vec()
        } else {
            CLASSIC_FLEET.to_vec()
        };
        self.no_touching = match opts.get(OPT_NO_TOUCHING) {
            Some(GameOptionValue::Bool(b)) => *b,
            _ => true,
        };
        self.bonus_shot = match opts.get(OPT_BONUS_SHOT) {
            Some(GameOptionValue::Bool(b)) => *b,
            _ => true,
        };

        let n = self.fleet_spec.len();
        self.vs_ai = players.len() == 1;

        let p0 = PlayerBoardState::new(Some(players[0].id), players[0].name.clone(), false, n);
        let mut p1 = if players.len() == 2 {
            PlayerBoardState::new(Some(players[1].id), players[1].name.clone(), false, n)
        } else {
            PlayerBoardState::new(None, "Admiral Bot".into(), true, n)
        };

        if p1.is_ai {
            let ai_ships = auto_place_fleet(&self.fleet_spec, self.no_touching, &mut self.rng)
                .ok_or_else(|| "Failed to auto-place AI fleet.".to_string())?;
            p1.ships = ai_ships.into_iter().map(Some).collect();
            p1.ready = true;
        }

        self.players = [p0, p1];
        self.phase = BattleshipPhase::Placement;
        self.phase_elapsed_secs = 0.0;
        self.active_seat = 0;
        self.turn_number = 0;
        self.aim_cell = None;
        self.pending_shot = None;
        self.last_shot_event = None;
        self.status_banner = if self.vs_ai {
            "DEPLOY YOUR FLEET VS. ADMIRAL BOT".into()
        } else {
            "DEPLOY YOUR FLEETS".into()
        };
        self.winner_seat = None;
        self.final_outcome = None;
        self.ai_think_timer = 0.0;
        self.ai_planned_target = None;
        self.pending_audio.clear();
        Ok(())
    }

    fn handle_input(&mut self, player_id: PlayerId, input: GameInput) {
        let GameInput::Battleship(bs_input) = input else {
            return;
        };
        let Some(seat) = self.seat_of(player_id) else {
            return;
        };

        match self.phase {
            BattleshipPhase::Placement => self.handle_placement_input(seat, bs_input),
            BattleshipPhase::Battle => {
                if seat != self.active_seat as usize {
                    return;
                }
                match bs_input {
                    BattleshipInput::AimCell { col, row } => {
                        if col < BATTLESHIP_GRID_SIZE && row < BATTLESHIP_GRID_SIZE {
                            let target_seat = 1 - seat;
                            let idx = (row as usize) * GRID + (col as usize);
                            if self.players[target_seat].public_cells[idx] == PublicCell::Unknown {
                                self.aim_cell = Some((col, row));
                                self.players[seat].feedback_notice = None;
                            }
                        }
                    }
                    BattleshipInput::Fire { col, row } => {
                        self.fire_shot(seat, col, row);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn tick(&mut self, dt_secs: f32) -> GameTickOutput {
        self.phase_elapsed_secs += dt_secs;

        match self.phase {
            BattleshipPhase::Placement => {}
            BattleshipPhase::ReadyBanner => {
                if self.phase_elapsed_secs >= READY_BANNER_SECS {
                    self.phase = BattleshipPhase::Battle;
                    self.phase_elapsed_secs = 0.0;
                    self.turn_number = 1;
                    self.ai_think_timer = 0.0;
                    self.ai_planned_target = None;
                    let active_name = self.players[self.active_seat as usize].name.to_uppercase();
                    self.status_banner = format!("{}'S TURN", active_name);
                }
            }
            BattleshipPhase::Battle => {
                if self.vs_ai && self.active_seat == 1 {
                    self.ai_think_timer += dt_secs;
                    if self.ai_think_timer >= AI_AIM_DELAY_SECS && self.ai_planned_target.is_none()
                    {
                        let target = self.choose_ai_target();
                        self.ai_planned_target = Some(target);
                        self.aim_cell = Some(target);
                    }
                    if self.ai_think_timer >= AI_FIRE_DELAY_SECS {
                        if let Some((col, row)) = self.ai_planned_target.take() {
                            self.fire_shot(1, col, row);
                        }
                    }
                }
            }
            BattleshipPhase::ShotResolve => {
                let total_dur = self
                    .pending_shot
                    .as_ref()
                    .map(|p| p.total_duration)
                    .unwrap_or(SHOT_RESOLVE_NORMAL_SECS);
                if let Some(ev) = self.last_shot_event.as_mut() {
                    ev.anim_progress = (self.phase_elapsed_secs / total_dur).clamp(0.0, 1.0);
                }
                if self.phase_elapsed_secs >= SHOT_IMPACT_SECS {
                    self.apply_pending_impact();
                }
                if self.phase_elapsed_secs >= total_dur {
                    self.finish_shot_resolution();
                }
            }
            BattleshipPhase::Finished => {
                if self.final_outcome.is_none() && self.phase_elapsed_secs >= FINISHED_REVEAL_SECS {
                    self.final_outcome = Some(self.build_outcome());
                }
            }
        }

        GameTickOutput {
            audio_commands: std::mem::take(&mut self.pending_audio),
            finished: self.final_outcome.clone(),
        }
    }

    fn hud_snapshot(&self) -> GameHudSnapshot {
        GameHudSnapshot::Battleship(Box::new(self.hud_for_seat(0)))
    }

    fn hud_snapshot_for_player(&self, player_id: PlayerId) -> GameHudSnapshot {
        let seat = self.seat_of(player_id).unwrap_or(0);
        GameHudSnapshot::Battleship(Box::new(self.hud_for_seat(seat)))
    }

    fn render_snapshot(&self) -> GameRenderSnapshot {
        let reveal = self.phase == BattleshipPhase::Finished;
        let to_public = |p: &PlayerBoardState| BattleshipPublicPlayer {
            name: p.name.clone(),
            is_ai: p.is_ai,
            ready: p.ready,
            ships_placed: p.ships_placed(),
            ships_total: self.fleet_spec.len() as u8,
            ships_remaining: p.ships_remaining(),
            shots_fired: p.shots_fired,
            hits_landed: p.hits_landed,
            cells: p.public_cells.clone(),
            sunk_ships: p.sunk_ships(),
            revealed_ships: if reveal { p.all_ships() } else { Vec::new() },
            fleet_status: p.fleet_status(&self.fleet_spec),
        };

        GameRenderSnapshot::Battleship(Box::new(BattleshipRenderState {
            phase: self.phase,
            grid_size: BATTLESHIP_GRID_SIZE,
            no_touching: self.no_touching,
            bonus_shot: self.bonus_shot,
            vs_ai: self.vs_ai,
            active_seat: self.active_seat,
            turn_number: self.turn_number,
            phase_elapsed_secs: self.phase_elapsed_secs,
            players: [to_public(&self.players[0]), to_public(&self.players[1])],
            aim_cell: self.aim_cell,
            last_shot: self.last_shot_event.clone(),
            status_banner: self.status_banner.clone(),
            winner_seat: self.winner_seat,
        }))
    }

    fn is_finished(&self) -> Option<MatchOutcome> {
        self.final_outcome.clone()
    }
}

pub fn format_coord(col: u8, row: u8) -> String {
    let letter = (b'A' + col.min(9)) as char;
    format!("{}{}", letter, row + 1)
}

pub fn ship_class_name(length: u8) -> &'static str {
    match length {
        5 => "BATTLESHIP",
        4 => "CRUISER",
        3 => "DESTROYER",
        2 => "SUBMARINE",
        _ => "PATROL BOAT",
    }
}

pub fn ship_cells(
    col: u8,
    row: u8,
    orientation: ShipOrientation,
    length: u8,
) -> Option<Vec<(u8, u8)>> {
    if length == 0 {
        return None;
    }
    let mut cells = Vec::with_capacity(length as usize);
    for i in 0..length {
        let (c, r) = match orientation {
            ShipOrientation::Horizontal => (col.checked_add(i)?, row),
            ShipOrientation::Vertical => (col, row.checked_add(i)?),
        };
        if c >= BATTLESHIP_GRID_SIZE || r >= BATTLESHIP_GRID_SIZE {
            return None;
        }
        cells.push((c, r));
    }
    Some(cells)
}

fn ship_contains(ship: PlacedShip, col: u8, row: u8) -> bool {
    match ship.orientation {
        ShipOrientation::Horizontal => {
            row == ship.row && col >= ship.col && col < ship.col + ship.length
        }
        ShipOrientation::Vertical => {
            col == ship.col && row >= ship.row && row < ship.row + ship.length
        }
    }
}

pub fn validate_ship_placement(
    existing: &[Option<PlacedShip>],
    ignore_index: Option<usize>,
    col: u8,
    row: u8,
    orientation: ShipOrientation,
    length: u8,
    no_touching: bool,
) -> Result<(), &'static str> {
    let Some(new_cells) = ship_cells(col, row, orientation, length) else {
        return Err("Ship goes outside the 10x10 grid.");
    };

    for (idx, maybe_other) in existing.iter().enumerate() {
        if Some(idx) == ignore_index {
            continue;
        }
        let Some(other) = maybe_other else {
            continue;
        };
        let other_cells =
            ship_cells(other.col, other.row, other.orientation, other.length).unwrap_or_default();
        for &(nc, nr) in &new_cells {
            for &(oc, or) in &other_cells {
                if nc == oc && nr == or {
                    return Err("Ships cannot overlap.");
                }
                if no_touching
                    && (nc as i32 - oc as i32).abs() <= 1
                    && (nr as i32 - or as i32).abs() <= 1
                {
                    return Err("Ships cannot touch (including corners).");
                }
            }
        }
    }
    Ok(())
}

fn clear_neighbors_around_ship(public_cells: &mut [PublicCell], ship: PlacedShip) {
    let cells = ship_cells(ship.col, ship.row, ship.orientation, ship.length).unwrap_or_default();
    for (sc, sr) in cells {
        for dr in -1i32..=1 {
            for dc in -1i32..=1 {
                let nc = sc as i32 + dc;
                let nr = sr as i32 + dr;
                if nc < 0 || nr < 0 || nc >= GRID as i32 || nr >= GRID as i32 {
                    continue;
                }
                let idx = (nr as usize) * GRID + (nc as usize);
                if public_cells[idx] == PublicCell::Unknown {
                    public_cells[idx] = PublicCell::Cleared;
                }
            }
        }
    }
}

fn axis_open_span(public_cells: &[PublicCell], col: u8, row: u8, horizontal: bool) -> u8 {
    let mut span = 1u8;
    let dirs = if horizontal {
        [(-1i32, 0i32), (1, 0)]
    } else {
        [(0, -1), (0, 1)]
    };
    for (dc, dr) in dirs {
        let mut c = col as i32 + dc;
        let mut r = row as i32 + dr;
        while c >= 0 && r >= 0 && c < GRID as i32 && r < GRID as i32 {
            let cell = public_cells[(r as usize) * GRID + (c as usize)];
            if cell == PublicCell::Unknown || cell == PublicCell::Hit {
                span = span.saturating_add(1);
                c += dc;
                r += dr;
            } else {
                break;
            }
        }
    }
    span
}

/// Guaranteed randomized backtracking fleet auto-placer (works reliably even for the dense
/// 10-ship German Schiffe versenken fleet with 8-way no-touching buffer).
pub fn auto_place_fleet(
    fleet_spec: &[u8],
    no_touching: bool,
    rng: &mut StdRng,
) -> Option<Vec<PlacedShip>> {
    // Place longest ships first while remembering original fleet index
    let mut order: Vec<(usize, u8)> = fleet_spec.iter().copied().enumerate().collect();
    order.sort_by_key(|a| std::cmp::Reverse(a.1));

    for _attempt in 0..32 {
        let mut placed: Vec<Option<PlacedShip>> = vec![None; fleet_spec.len()];
        let mut budget = 4_000usize;
        if backtrack_place(&order, 0, no_touching, &mut placed, rng, &mut budget) {
            return Some(placed.into_iter().map(|s| s.unwrap()).collect());
        }
    }
    None
}

fn backtrack_place(
    order: &[(usize, u8)],
    step: usize,
    no_touching: bool,
    placed: &mut [Option<PlacedShip>],
    rng: &mut StdRng,
    budget: &mut usize,
) -> bool {
    if step >= order.len() {
        return true;
    }
    if *budget == 0 {
        return false;
    }
    *budget -= 1;

    let (ship_idx, length) = order[step];
    let mut candidates = Vec::with_capacity(GRID_CELLS * 2);
    for row in 0..BATTLESHIP_GRID_SIZE {
        for col in 0..BATTLESHIP_GRID_SIZE {
            for orientation in [ShipOrientation::Horizontal, ShipOrientation::Vertical] {
                if validate_ship_placement(
                    placed,
                    Some(ship_idx),
                    col,
                    row,
                    orientation,
                    length,
                    no_touching,
                )
                .is_ok()
                {
                    candidates.push((col, row, orientation));
                }
            }
        }
    }
    candidates.shuffle(rng);

    for (col, row, orientation) in candidates {
        placed[ship_idx] = Some(PlacedShip {
            id: ship_idx as u8,
            length,
            col,
            row,
            orientation,
            hits: 0,
            sunk: false,
        });
        if backtrack_place(order, step + 1, no_touching, placed, rng, budget) {
            return true;
        }
        placed[ship_idx] = None;
        if *budget == 0 {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::CarColor;

    fn make_slots(count: usize) -> Vec<PlayerSlot> {
        (0..count)
            .map(|i| PlayerSlot {
                id: PlayerId(i as u32 + 1),
                name: format!("P{}", i + 1),
                seat: i as u8,
                car_color: CarColor::ALL[i],
            })
            .collect()
    }

    fn default_opts(
        german: bool,
        no_touching: bool,
        bonus_shot: bool,
    ) -> BTreeMap<String, GameOptionValue> {
        let mut m = BTreeMap::new();
        m.insert(
            OPT_FLEET_PRESET.into(),
            GameOptionValue::Choice(if german { 1 } else { 0 }),
        );
        m.insert(OPT_NO_TOUCHING.into(), GameOptionValue::Bool(no_touching));
        m.insert(OPT_BONUS_SHOT.into(), GameOptionValue::Bool(bonus_shot));
        m
    }

    #[test]
    fn auto_placer_succeeds_for_500_seeds_classic_and_german_no_touching() {
        for seed in 0..250u64 {
            let mut rng = StdRng::seed_from_u64(seed);
            let classic = auto_place_fleet(CLASSIC_FLEET, true, &mut rng)
                .expect("classic 5-ship placement must succeed");
            assert_eq!(classic.len(), CLASSIC_FLEET.len());
            let opts: Vec<Option<PlacedShip>> = classic.iter().copied().map(Some).collect();
            for (i, s) in classic.iter().enumerate() {
                assert!(validate_ship_placement(
                    &opts,
                    Some(i),
                    s.col,
                    s.row,
                    s.orientation,
                    s.length,
                    true
                )
                .is_ok());
            }

            let german = auto_place_fleet(GERMAN_FLEET, true, &mut rng)
                .expect("german 10-ship placement must succeed");
            assert_eq!(german.len(), GERMAN_FLEET.len());
            let opts_g: Vec<Option<PlacedShip>> = german.iter().copied().map(Some).collect();
            for (i, s) in german.iter().enumerate() {
                assert!(validate_ship_placement(
                    &opts_g,
                    Some(i),
                    s.col,
                    s.row,
                    s.orientation,
                    s.length,
                    true
                )
                .is_ok());
            }
        }
    }

    #[test]
    fn placement_validation_enforces_bounds_overlap_and_touching_rules() {
        let mut ships: Vec<Option<PlacedShip>> = vec![None; 5];
        // Out of bounds
        assert!(validate_ship_placement(
            &ships,
            Some(0),
            7,
            0,
            ShipOrientation::Horizontal,
            5,
            true
        )
        .is_err());

        // Valid ship 0 at (2, 2)..(6, 2)
        ships[0] = Some(PlacedShip {
            id: 0,
            length: 5,
            col: 2,
            row: 2,
            orientation: ShipOrientation::Horizontal,
            hits: 0,
            sunk: false,
        });

        // Diagonal corner touch at (1, 1) rejected when no_touching == true
        assert!(validate_ship_placement(
            &ships,
            Some(1),
            0,
            1,
            ShipOrientation::Horizontal,
            2,
            true
        )
        .is_err());

        // Same placement allowed when no_touching == false
        assert!(validate_ship_placement(
            &ships,
            Some(1),
            0,
            1,
            ShipOrientation::Horizontal,
            2,
            false
        )
        .is_ok());

        // Repositioning ship 0 in place (rotating at (2, 2)) succeeds because ignore_index skips self
        assert!(
            validate_ship_placement(&ships, Some(0), 2, 2, ShipOrientation::Vertical, 5, true)
                .is_ok()
        );
    }

    #[test]
    fn privacy_tv_and_opponent_never_leak_unhit_ships_until_finished() {
        let mut game = BattleshipGame::with_seed(42);
        let slots = make_slots(2);
        game.start(&slots, &default_opts(false, true, true))
            .unwrap();

        game.handle_input(
            PlayerId(1),
            GameInput::Battleship(BattleshipInput::AutoPlace),
        );
        game.handle_input(
            PlayerId(2),
            GameInput::Battleship(BattleshipInput::AutoPlace),
        );

        // During Placement: TV must have empty revealed_ships and all Unknown cells
        let GameRenderSnapshot::Battleship(tv) = game.render_snapshot() else {
            panic!("expected Battleship render snapshot");
        };
        assert!(tv.players[0].revealed_ships.is_empty());
        assert!(tv.players[1].revealed_ships.is_empty());
        assert!(tv.players[0]
            .cells
            .iter()
            .all(|&c| c == PublicCell::Unknown));
        assert!(tv.players[1]
            .cells
            .iter()
            .all(|&c| c == PublicCell::Unknown));

        // Player 1 HUD has own ships, but enemy_board is completely Unknown
        let GameHudSnapshot::Battleship(h1) = game.hud_snapshot_for_player(PlayerId(1)) else {
            panic!("expected Battleship hud");
        };
        assert!(h1.my_ships.iter().all(|s| s.is_some()));
        assert!(h1.enemy_board.iter().all(|&c| c == PublicCell::Unknown));
        assert!(h1.enemy_sunk_ships.is_empty());

        // Player 2 HUD has P2's ships, distinct from P1's
        let GameHudSnapshot::Battleship(h2) = game.hud_snapshot_for_player(PlayerId(2)) else {
            panic!("expected Battleship hud");
        };
        assert_ne!(h1.my_ships, h2.my_ships);
    }

    #[test]
    fn combat_bonus_shot_sinking_auto_clear_and_victory_reveal() {
        let mut game = BattleshipGame::with_seed(7);
        let slots = make_slots(2);
        game.start(&slots, &default_opts(false, true, true))
            .unwrap();

        // Manually place deterministic fleets for P1 and P2
        for (pid, offset) in [(PlayerId(1), 0u8), (PlayerId(2), 0u8)] {
            for i in 0..CLASSIC_FLEET.len() {
                game.handle_input(
                    pid,
                    GameInput::Battleship(BattleshipInput::PlaceShip {
                        ship_index: i as u8,
                        col: offset,
                        row: (i as u8) * 2,
                        orientation: ShipOrientation::Horizontal,
                    }),
                );
            }
            game.handle_input(pid, GameInput::Battleship(BattleshipInput::ConfirmReady));
        }

        // Advance past ReadyBanner
        game.tick(READY_BANNER_SECS + 0.1);
        assert_eq!(game.phase, BattleshipPhase::Battle);

        let shooter_seat = game.active_seat as usize;
        let shooter_id = PlayerId(shooter_seat as u32 + 1);

        // Sink the 2-cell destroyer at row 8, cols 0..=1
        game.handle_input(
            shooter_id,
            GameInput::Battleship(BattleshipInput::Fire { col: 0, row: 8 }),
        );
        game.tick(SHOT_RESOLVE_NORMAL_SECS + 0.05);
        // Hit + bonus_shot => still shooter's turn!
        assert_eq!(game.active_seat as usize, shooter_seat);
        assert_eq!(game.phase, BattleshipPhase::Battle);

        // Second shot sinks the ship!
        game.handle_input(
            shooter_id,
            GameInput::Battleship(BattleshipInput::Fire { col: 1, row: 8 }),
        );
        game.tick(SHOT_RESOLVE_SUNK_SECS + 0.05);

        let defender_seat = 1 - shooter_seat;
        // Cells (0,8) and (1,8) must be Sunk, and adjacent water (2,8) & (0,7) & (0,9) must be Cleared!
        assert_eq!(
            game.players[defender_seat].public_cells[8 * GRID],
            PublicCell::Sunk
        );
        assert_eq!(
            game.players[defender_seat].public_cells[8 * GRID + 1],
            PublicCell::Sunk
        );
        assert_eq!(
            game.players[defender_seat].public_cells[8 * GRID + 2],
            PublicCell::Cleared
        );
        assert_eq!(
            game.players[defender_seat].public_cells[7 * GRID],
            PublicCell::Cleared
        );
        assert_eq!(
            game.players[defender_seat].public_cells[9 * GRID],
            PublicCell::Cleared
        );

        // Firing into Cleared cell is rejected
        assert!(!game.fire_shot(shooter_seat, 2, 8));

        // Miss at (9, 9) swaps turn
        game.handle_input(
            shooter_id,
            GameInput::Battleship(BattleshipInput::Fire { col: 9, row: 9 }),
        );
        game.tick(SHOT_RESOLVE_NORMAL_SECS + 0.05);
        assert_eq!(game.active_seat as usize, defender_seat);
    }

    #[test]
    fn full_1p_game_against_admiral_bot_completes_cleanly() {
        let mut game = BattleshipGame::with_seed(99);
        let slots = make_slots(1);
        game.start(&slots, &default_opts(false, true, false))
            .unwrap();

        // AI is already ready in 1P mode
        assert!(game.players[1].ready);
        game.handle_input(
            PlayerId(1),
            GameInput::Battleship(BattleshipInput::AutoPlace),
        );
        game.handle_input(
            PlayerId(1),
            GameInput::Battleship(BattleshipInput::ConfirmReady),
        );

        let mut finished = None;
        for _step in 0..8_000 {
            if game.phase == BattleshipPhase::Battle && game.active_seat == 0 {
                // Human fires at first Unknown cell
                if let Some(idx) = game.players[1]
                    .public_cells
                    .iter()
                    .position(|&c| c == PublicCell::Unknown)
                {
                    let col = (idx % GRID) as u8;
                    let row = (idx / GRID) as u8;
                    game.handle_input(
                        PlayerId(1),
                        GameInput::Battleship(BattleshipInput::Fire { col, row }),
                    );
                }
            }
            let out = game.tick(0.1);
            if let Some(outcome) = out.finished {
                finished = Some(outcome);
                break;
            }
        }

        let outcome = finished.expect("1P game vs Admiral Bot should finish cleanly");
        assert!(outcome.winner_name.is_some());
        let GameRenderSnapshot::Battleship(tv) = game.render_snapshot() else {
            panic!("expected Battleship render snapshot");
        };
        assert_eq!(tv.phase, BattleshipPhase::Finished);
        assert_eq!(tv.players[0].revealed_ships.len(), CLASSIC_FLEET.len());
        assert_eq!(tv.players[1].revealed_ships.len(), CLASSIC_FLEET.len());
    }
}
