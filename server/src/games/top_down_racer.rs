use crate::games::{AudioCommand, GameTickOutput, Minigame, PlayerSlot};
use protocol::tracks::{
    build_track, closest_track_sample, grid_pose, track_names, TrackDefinition, TRACK_WORLD_HALF_H,
    TRACK_WORLD_HALF_W,
};
use protocol::{
    CarColor, GameHudSnapshot, GameId, GameInput, GameOptionKind, GameOptionSpec, GameOptionValue,
    GameRenderSnapshot, MatchOutcome, MinigameMetadata, PlayerId, RacePhase, RacerCarHudRow,
    RacerCarSnapshot, TopDownRacerHudState, TopDownRacerInput, TopDownRacerRenderState,
    TouchLayoutSpec,
};
use std::collections::BTreeMap;
use std::f32::consts::{PI, TAU};

pub const OPT_TRACK_ID: &str = "track_id";
pub const OPT_LAPS: &str = "laps";

/// Car geometry in logical track coordinates (`X in [-1, 1], Y in [-0.5, 0.5]`).
pub const CAR_HALF_LEN: f32 = 0.022;
pub const CAR_HALF_WID: f32 = 0.012;
pub const CAR_RADIUS: f32 = 0.016;

/// Arcade handling constants tuned for crisp single-screen top-down racing.
pub const MAX_FWD_SPEED: f32 = 0.48;
pub const MAX_REV_SPEED: f32 = 0.20;
const CURB_SPEED_MULT: f32 = 0.92;
const GRASS_SPEED_MULT: f32 = 0.42;

const ACCEL_RATE: f32 = 0.95;
const BRAKE_RATE: f32 = 1.65;
const COAST_DRAG_ASPHALT: f32 = 0.52;
const COAST_DRAG_GRASS: f32 = 1.45;
const LATERAL_GRIP_ASPHALT: f32 = 11.5;
const LATERAL_GRIP_CURB: f32 = 8.5;
const LATERAL_GRIP_GRASS: f32 = 5.5;
const MAX_TURN_RATE: f32 = 3.45; // rad/s at full steer

const CAR_BUMP_RESTITUTION: f32 = 0.52;
const COUNTDOWN_TOTAL_SECS: f32 = 3.0;
const POST_WINNER_GRACE_SECS: f32 = 5.0;

const WALL_MARGIN_X: f32 = TRACK_WORLD_HALF_W - CAR_RADIUS - 0.01;
const WALL_MARGIN_Y: f32 = TRACK_WORLD_HALF_H - CAR_RADIUS - 0.01;

#[derive(Debug, Clone)]
struct CarState {
    player_id: PlayerId,
    name: String,
    seat: u8,
    color: CarColor,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    heading: f32,
    throttle: f32,
    steer: f32,
    signed_speed: f32,
    on_track: bool,
    on_curb: bool,
    lap: u8,
    /// Ordered checkpoints: 1 (25%) -> 2 (50%) -> 3 (75%) -> 0 (armed for Start/Finish).
    next_checkpoint: u8,
    prev_progress: f32,
    progress: f32,
    lap_start_secs: f32,
    best_lap_secs: Option<f32>,
    finished: bool,
    finish_time_secs: Option<f32>,
    placement: u8,
}

impl CarState {
    fn sort_key(&self) -> (u8, f32) {
        if self.finished {
            // Finished cars rank ahead of unfinished cars, ordered by lowest finish time.
            (0, self.finish_time_secs.unwrap_or(f32::MAX))
        } else {
            let eff_prog = if self.next_checkpoint == 1 && self.progress > 0.80 {
                self.progress - 1.0
            } else {
                self.progress
            };
            // Higher lap + progress ranks better, so negate for ascending sort.
            (1, -((self.lap as f32) + eff_prog))
        }
    }
}

pub struct TopDownRacerGame {
    track: TrackDefinition,
    total_laps: u8,
    time_trial: bool,
    phase: RacePhase,
    countdown_secs: f32,
    last_countdown_int: u8,
    race_elapsed_secs: f32,
    first_finish_secs: Option<f32>,
    cars: Vec<CarState>,
}

impl Default for TopDownRacerGame {
    fn default() -> Self {
        Self::new()
    }
}

impl TopDownRacerGame {
    pub fn new() -> Self {
        Self {
            track: build_track(1),
            total_laps: 3,
            time_trial: true,
            phase: RacePhase::Countdown,
            countdown_secs: COUNTDOWN_TOTAL_SECS,
            last_countdown_int: 3,
            race_elapsed_secs: 0.0,
            first_finish_secs: None,
            cars: Vec::new(),
        }
    }

    pub fn option_schema_static() -> Vec<GameOptionSpec> {
        vec![
            GameOptionSpec {
                key: OPT_TRACK_ID.into(),
                label: "Track".into(),
                description: "Choose one of 9 single-screen circuits".into(),
                kind: GameOptionKind::Choice {
                    options: track_names(),
                    default: 1, // Sketch GP
                },
            },
            GameOptionSpec {
                key: OPT_LAPS.into(),
                label: "Laps to Win".into(),
                description: "Number of laps per race or time trial".into(),
                kind: GameOptionKind::IntRange {
                    min: 1,
                    max: 20,
                    step: 1,
                    default: 3,
                    unit: "".into(),
                },
            },
        ]
    }

    pub fn metadata_static() -> MinigameMetadata {
        MinigameMetadata {
            id: GameId::TopDownRacer,
            name: "Top-Down Racer".into(),
            description:
                "1-4 player top-down arcade racing across 9 single-screen tracks (1P = Time Trial)."
                    .into(),
            min_players: 1,
            max_players: 4,
            options: Self::option_schema_static(),
            hud_hint: "Left: Forward/Reverse speed • Right: Steer Left/Right".into(),
        }
    }

    fn update_placements(&mut self) {
        let mut order: Vec<(usize, (u8, f32))> = self
            .cars
            .iter()
            .enumerate()
            .map(|(i, c)| (i, c.sort_key()))
            .collect();
        order.sort_by(|a, b| a.1 .0.cmp(&b.1 .0).then_with(|| a.1 .1.total_cmp(&b.1 .1)));
        for (rank, (idx, _)) in order.into_iter().enumerate() {
            self.cars[idx].placement = (rank + 1) as u8;
        }
    }

    fn step_car(
        car: &mut CarState,
        track: &TrackDefinition,
        total_laps: u8,
        race_elapsed_secs: f32,
        dt: f32,
        audio: &mut Vec<AudioCommand>,
    ) {
        let closest_before = closest_track_sample(track, car.x, car.y);
        let curb_limit = track.road_half_width + track.curb_width;
        car.on_track = closest_before.distance <= curb_limit;
        car.on_curb = closest_before.distance > track.road_half_width
            && closest_before.distance <= curb_limit;

        let speed_mult = if closest_before.distance <= track.road_half_width {
            1.0
        } else if car.on_curb {
            CURB_SPEED_MULT
        } else {
            GRASS_SPEED_MULT
        };

        let lateral_grip = if closest_before.distance <= track.road_half_width {
            LATERAL_GRIP_ASPHALT
        } else if car.on_curb {
            LATERAL_GRIP_CURB
        } else {
            LATERAL_GRIP_GRASS
        };

        let coast_drag = if car.on_track {
            COAST_DRAG_ASPHALT
        } else {
            COAST_DRAG_GRASS
        };

        // Once finished, car gently coasts to a stop.
        let throttle = if car.finished { 0.0 } else { car.throttle };
        let steer = if car.finished { 0.0 } else { car.steer };

        let (sin_h, cos_h) = car.heading.sin_cos();
        let fwd_x = cos_h;
        let fwd_y = sin_h;
        let right_x = -sin_h;
        let right_y = cos_h;

        let mut v_fwd = car.vx * fwd_x + car.vy * fwd_y;
        let mut v_lat = car.vx * right_x + car.vy * right_y;

        // Steering yaw rate scales smoothly with movement speed; reverses naturally in reverse.
        let speed_abs = v_fwd.abs();
        let steer_authority = (speed_abs / 0.10).clamp(0.0, 1.0);
        let reverse_sign = if v_fwd < -0.015 { -1.0 } else { 1.0 };
        car.heading = (car.heading + steer * MAX_TURN_RATE * steer_authority * reverse_sign * dt)
            .rem_euclid(TAU);

        // Target speed model ("set speed, forward or reverse", coasting when neutral)
        let max_fwd = MAX_FWD_SPEED * speed_mult;
        let max_rev = MAX_REV_SPEED * speed_mult;

        if throttle.abs() > 0.01 {
            let target_speed = if throttle > 0.0 {
                throttle * max_fwd
            } else {
                throttle * max_rev
            };
            let diff = target_speed - v_fwd;
            // Opposing current travel direction applies stronger braking force.
            let braking = (target_speed > 0.0 && v_fwd < -0.01)
                || (target_speed < 0.0 && v_fwd > 0.01)
                || (diff.signum() != v_fwd.signum() && v_fwd.abs() > target_speed.abs());
            let rate = if braking { BRAKE_RATE } else { ACCEL_RATE };
            let max_step = rate * dt;
            if diff.abs() <= max_step {
                v_fwd = target_speed;
            } else {
                v_fwd += diff.signum() * max_step;
            }
        } else {
            // Smooth coasting deceleration to rest when thumb lifted
            let decel = coast_drag * dt;
            if v_fwd.abs() <= decel {
                v_fwd = 0.0;
            } else {
                v_fwd -= v_fwd.signum() * decel;
            }
        }

        // Enforce surface speed cap smoothly (entering grass scrubs excess speed rapidly)
        if v_fwd > max_fwd {
            v_fwd = (v_fwd - 1.8 * dt).max(max_fwd);
        } else if v_fwd < -max_rev {
            v_fwd = (v_fwd + 1.8 * dt).min(-max_rev);
        }

        // Exponential lateral grip (kills unwanted sideways sliding while leaving light drift)
        v_lat *= (-lateral_grip * dt).exp();

        // Reconstruct world velocity along updated heading
        let (new_sin, new_cos) = car.heading.sin_cos();
        car.vx = new_cos * v_fwd - new_sin * v_lat;
        car.vy = new_sin * v_fwd + new_cos * v_lat;
        car.signed_speed = v_fwd;

        // Integrate position and clamp to outer screen walls with gentle bounce
        car.x += car.vx * dt;
        car.y += car.vy * dt;

        if car.x < -WALL_MARGIN_X {
            car.x = -WALL_MARGIN_X;
            car.vx = car.vx.abs() * 0.35;
        } else if car.x > WALL_MARGIN_X {
            car.x = WALL_MARGIN_X;
            car.vx = -car.vx.abs() * 0.35;
        }
        if car.y < -WALL_MARGIN_Y {
            car.y = -WALL_MARGIN_Y;
            car.vy = car.vy.abs() * 0.35;
        } else if car.y > WALL_MARGIN_Y {
            car.y = WALL_MARGIN_Y;
            car.vy = -car.vy.abs() * 0.35;
        }

        // Checkpoint & lap progression
        let closest_after = closest_track_sample(track, car.x, car.y);
        car.prev_progress = car.progress;
        car.progress = closest_after.progress;
        let near_corridor = closest_after.distance <= (track.road_half_width * 2.6 + 0.04);

        if !car.finished && near_corridor {
            match car.next_checkpoint {
                1 if (0.18..=0.38).contains(&car.progress) => {
                    car.next_checkpoint = 2;
                }
                2 if (0.43..=0.63).contains(&car.progress) => {
                    car.next_checkpoint = 3;
                }
                3 if (0.68..=0.88).contains(&car.progress) => {
                    car.next_checkpoint = 0;
                }
                0 if car.prev_progress > 0.80 && car.progress < 0.20 => {
                    let lap_time = (race_elapsed_secs - car.lap_start_secs).max(0.01);
                    car.best_lap_secs = Some(match car.best_lap_secs {
                        Some(best) => best.min(lap_time),
                        None => lap_time,
                    });
                    car.lap_start_secs = race_elapsed_secs;
                    car.next_checkpoint = 1;
                    car.lap = car.lap.saturating_add(1);

                    if car.lap > total_laps {
                        car.finished = true;
                        car.finish_time_secs = Some(race_elapsed_secs);
                        audio.push(AudioCommand::LapCompleted { final_lap: true });
                    } else {
                        audio.push(AudioCommand::LapCompleted {
                            final_lap: car.lap == total_laps,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn resolve_car_collisions(&mut self, audio: &mut Vec<AudioCommand>) {
        let n = self.cars.len();
        let min_dist = CAR_RADIUS * 2.0;

        for i in 0..n {
            for j in (i + 1)..n {
                let dx = self.cars[j].x - self.cars[i].x;
                let dy = self.cars[j].y - self.cars[i].y;
                let dist_sq = dx * dx + dy * dy;
                if dist_sq < min_dist * min_dist {
                    let dist = dist_sq.sqrt();
                    let (nx, ny) = if dist > 1e-5 {
                        (dx / dist, dy / dist)
                    } else {
                        (1.0, 0.0)
                    };
                    let overlap = (min_dist - dist) * 0.5 + 1e-4;
                    self.cars[i].x -= nx * overlap;
                    self.cars[i].y -= ny * overlap;
                    self.cars[j].x += nx * overlap;
                    self.cars[j].y += ny * overlap;

                    let rvx = self.cars[j].vx - self.cars[i].vx;
                    let rvy = self.cars[j].vy - self.cars[i].vy;
                    let vn = rvx * nx + rvy * ny;
                    if vn < 0.0 {
                        let impulse = -(1.0 + CAR_BUMP_RESTITUTION) * vn * 0.5;
                        self.cars[i].vx -= nx * impulse;
                        self.cars[i].vy -= ny * impulse;
                        self.cars[j].vx += nx * impulse;
                        self.cars[j].vy += ny * impulse;

                        let impact = (-vn / (MAX_FWD_SPEED * 1.4)).clamp(0.08, 1.0);
                        if -vn > 0.04 {
                            let pan = ((self.cars[i].x + self.cars[j].x) * 0.5).clamp(-1.0, 1.0);
                            audio.push(AudioCommand::CarBump {
                                intensity: impact,
                                pan,
                            });
                        }
                    }
                }
            }
        }
    }

    fn build_outcome(&self) -> MatchOutcome {
        let mut ranked: Vec<&CarState> = self.cars.iter().collect();
        ranked.sort_by_key(|c| c.placement);

        if self.time_trial {
            if let Some(c) = ranked.first() {
                let total = format_time(c.finish_time_secs.unwrap_or(self.race_elapsed_secs));
                let best = c
                    .best_lap_secs
                    .map(format_time)
                    .unwrap_or_else(|| total.clone());
                return MatchOutcome {
                    winner_name: Some(c.name.clone()),
                    summary: format!(
                        "{} finished {} {} in {} (Best Lap: {})",
                        c.name,
                        self.total_laps,
                        if self.total_laps == 1 { "lap" } else { "laps" },
                        total,
                        best
                    ),
                };
            }
        }

        let winner = ranked.first().map(|c| c.name.clone());
        let parts: Vec<String> = ranked
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let pos = idx + 1;
                if let Some(t) = c.finish_time_secs {
                    format!("{}. {} ({})", pos, c.name, format_time(t))
                } else {
                    let lap_disp = c.lap.min(self.total_laps);
                    format!("{}. {} (Lap {}/{})", pos, c.name, lap_disp, self.total_laps)
                }
            })
            .collect();

        MatchOutcome {
            winner_name: winner,
            summary: parts.join("  •  "),
        }
    }
}

pub fn format_time(secs: f32) -> String {
    let clamped = secs.max(0.0);
    let mins = (clamped / 60.0).floor() as u32;
    let rem = clamped - (mins as f32) * 60.0;
    format!("{:02}:{:05.2}", mins, rem)
}

impl Minigame for TopDownRacerGame {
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
        let color = self
            .cars
            .iter()
            .find(|c| c.seat == seat)
            .map(|c| c.color)
            .unwrap_or(CarColor::Red);
        TouchLayoutSpec::TopDownRacerPad {
            car_color: color,
            time_trial: self.time_trial,
        }
    }

    fn start(
        &mut self,
        players: &[PlayerSlot],
        opts: &BTreeMap<String, GameOptionValue>,
    ) -> Result<(), String> {
        if players.is_empty() || players.len() > 4 {
            return Err("Top-Down Racer requires 1 to 4 players.".into());
        }
        self.validate_options(opts)?;

        let track_id = match opts.get(OPT_TRACK_ID) {
            Some(GameOptionValue::Choice(id)) => *id,
            _ => 1,
        };
        let total_laps = match opts.get(OPT_LAPS) {
            Some(GameOptionValue::Int(n)) => (*n).clamp(1, 20) as u8,
            _ => 3,
        };

        self.track = build_track(track_id);
        self.total_laps = total_laps;
        self.time_trial = players.len() == 1;
        self.phase = RacePhase::Countdown;
        self.countdown_secs = COUNTDOWN_TOTAL_SECS;
        self.last_countdown_int = 4; // triggers immediate beep on first tick at "3"
        self.race_elapsed_secs = 0.0;
        self.first_finish_secs = None;
        self.cars.clear();

        for (slot_idx, p) in players.iter().enumerate() {
            let pose = grid_pose(&self.track, slot_idx, players.len());
            let sample = closest_track_sample(&self.track, pose.x, pose.y);
            self.cars.push(CarState {
                player_id: p.id,
                name: p.name.clone(),
                seat: p.seat,
                color: p.car_color,
                x: pose.x,
                y: pose.y,
                vx: 0.0,
                vy: 0.0,
                heading: pose.heading,
                throttle: 0.0,
                steer: 0.0,
                signed_speed: 0.0,
                on_track: true,
                on_curb: false,
                lap: 1,
                next_checkpoint: 1,
                prev_progress: sample.progress,
                progress: sample.progress,
                lap_start_secs: 0.0,
                best_lap_secs: None,
                finished: false,
                finish_time_secs: None,
                placement: (slot_idx + 1) as u8,
            });
        }

        self.update_placements();
        Ok(())
    }

    fn handle_input(&mut self, player_id: PlayerId, input: GameInput) {
        if let GameInput::TopDownRacer(TopDownRacerInput {
            throttle, steer, ..
        }) = input
        {
            if let Some(car) = self.cars.iter_mut().find(|c| c.player_id == player_id) {
                car.throttle = if throttle.is_finite() {
                    throttle.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                car.steer = if steer.is_finite() {
                    steer.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
            }
        }
    }

    fn tick(&mut self, dt_secs: f32) -> GameTickOutput {
        let mut out = GameTickOutput::default();
        if self.phase == RacePhase::Finished || dt_secs <= 0.0 {
            return out;
        }

        if self.phase == RacePhase::Countdown {
            let current_int = self.countdown_secs.ceil().max(0.0) as u8;
            if current_int > 0 && current_int < self.last_countdown_int {
                self.last_countdown_int = current_int;
                out.audio_commands
                    .push(AudioCommand::CountdownBeep { final_go: false });
            }

            self.countdown_secs = (self.countdown_secs - dt_secs).max(0.0);
            if self.countdown_secs <= 0.0 {
                self.phase = RacePhase::Racing;
                out.audio_commands
                    .push(AudioCommand::CountdownBeep { final_go: true });
            }
            return out;
        }

        // Racing phase
        self.race_elapsed_secs += dt_secs;

        let track = &self.track;
        let total_laps = self.total_laps;
        let elapsed = self.race_elapsed_secs;
        for car in &mut self.cars {
            Self::step_car(
                car,
                track,
                total_laps,
                elapsed,
                dt_secs,
                &mut out.audio_commands,
            );
        }

        if self.cars.len() > 1 {
            self.resolve_car_collisions(&mut out.audio_commands);
        }

        self.update_placements();

        // Check race completion
        let any_finished = self.cars.iter().any(|c| c.finished);
        let all_finished = !self.cars.is_empty() && self.cars.iter().all(|c| c.finished);

        if any_finished && self.first_finish_secs.is_none() {
            self.first_finish_secs = Some(self.race_elapsed_secs);
        }

        let grace_expired = self
            .first_finish_secs
            .map(|t| self.race_elapsed_secs - t >= POST_WINNER_GRACE_SECS)
            .unwrap_or(false);

        if all_finished || (any_finished && (self.time_trial || grace_expired)) {
            self.phase = RacePhase::Finished;
            out.audio_commands.push(AudioCommand::SilenceContinuous);
            out.audio_commands.push(AudioCommand::MatchEnded);
            out.finished = Some(self.build_outcome());
            return out;
        }

        // Continuous engine hum & off-track gravel texture
        let mut max_norm_speed = 0.0_f32;
        let mut off_track_energy = 0.0_f32;
        for car in &self.cars {
            let norm = (car.signed_speed.abs() / MAX_FWD_SPEED).clamp(0.0, 1.0);
            if norm > max_norm_speed {
                max_norm_speed = norm;
            }
            if !car.on_track && norm > off_track_energy {
                off_track_energy = norm;
            }
        }
        out.audio_commands.push(AudioCommand::EngineHum {
            total_speed: max_norm_speed,
            off_track: off_track_energy,
        });

        out
    }

    fn hud_snapshot(&self) -> GameHudSnapshot {
        GameHudSnapshot::TopDownRacer(TopDownRacerHudState {
            track_name: self.track.name.clone(),
            total_laps: self.total_laps,
            time_trial: self.time_trial,
            phase: self.phase,
            countdown_secs: self.countdown_secs,
            race_elapsed_secs: self.race_elapsed_secs,
            cars: self
                .cars
                .iter()
                .map(|c| RacerCarHudRow {
                    player_id: c.player_id,
                    name: c.name.clone(),
                    color: c.color,
                    lap: c.lap.min(self.total_laps),
                    placement: c.placement,
                    finished: c.finished,
                    finish_time_secs: c.finish_time_secs,
                    best_lap_secs: c.best_lap_secs,
                    current_lap_secs: if c.finished {
                        0.0
                    } else {
                        (self.race_elapsed_secs - c.lap_start_secs).max(0.0)
                    },
                })
                .collect(),
        })
    }

    fn render_snapshot(&self) -> GameRenderSnapshot {
        GameRenderSnapshot::TopDownRacer(TopDownRacerRenderState {
            track_id: self.track.id,
            total_laps: self.total_laps,
            time_trial: self.time_trial,
            phase: self.phase,
            countdown_secs: self.countdown_secs,
            race_elapsed_secs: self.race_elapsed_secs,
            cars: self
                .cars
                .iter()
                .map(|c| RacerCarSnapshot {
                    player_id: c.player_id,
                    name: c.name.clone(),
                    color: c.color,
                    x: c.x,
                    y: c.y,
                    heading: c.heading,
                    speed: c.signed_speed,
                    on_track: c.on_track,
                    lap: c.lap.min(self.total_laps),
                    finished: c.finished,
                    finish_time_secs: c.finish_time_secs,
                    best_lap_secs: c.best_lap_secs,
                    placement: c.placement,
                })
                .collect(),
        })
    }

    fn is_finished(&self) -> Option<MatchOutcome> {
        if self.phase == RacePhase::Finished {
            Some(self.build_outcome())
        } else {
            None
        }
    }
}

/// Linearly interpolates two consecutive Top-Down Racer simulation snapshots
/// with shortest-path angular interpolation for smooth 60 Hz TV rendering.
pub fn interpolate_top_down_racer(
    prev: &TopDownRacerRenderState,
    curr: &TopDownRacerRenderState,
    alpha: f32,
) -> TopDownRacerRenderState {
    let t = alpha.clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * t;

    let cars = curr
        .cars
        .iter()
        .map(|c| {
            if let Some(p) = prev.cars.iter().find(|pc| pc.player_id == c.player_id) {
                let mut dh = (c.heading - p.heading) % TAU;
                if dh > PI {
                    dh -= TAU;
                } else if dh < -PI {
                    dh += TAU;
                }
                let mut out = c.clone();
                out.x = lerp(p.x, c.x);
                out.y = lerp(p.y, c.y);
                out.heading = (p.heading + dh * t).rem_euclid(TAU);
                out.speed = lerp(p.speed, c.speed);
                out
            } else {
                c.clone()
            }
        })
        .collect();

    TopDownRacerRenderState {
        track_id: curr.track_id,
        total_laps: curr.total_laps,
        time_trial: curr.time_trial,
        phase: curr.phase,
        countdown_secs: lerp(prev.countdown_secs, curr.countdown_secs),
        race_elapsed_secs: lerp(prev.race_elapsed_secs, curr.race_elapsed_secs),
        cars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(id: u32, name: &str, seat: u8, color: CarColor) -> PlayerSlot {
        PlayerSlot {
            id: PlayerId(id),
            name: name.into(),
            seat,
            car_color: color,
        }
    }

    fn race_opts(track_id: u8, laps: i32) -> BTreeMap<String, GameOptionValue> {
        let mut map = BTreeMap::new();
        map.insert(OPT_TRACK_ID.into(), GameOptionValue::Choice(track_id));
        map.insert(OPT_LAPS.into(), GameOptionValue::Int(laps));
        map
    }

    fn skip_countdown(game: &mut TopDownRacerGame) {
        for _ in 0..400 {
            game.tick(1.0 / 120.0);
            if game.phase == RacePhase::Racing {
                return;
            }
        }
        panic!("countdown did not finish");
    }

    #[test]
    fn countdown_locks_cars_and_emits_beeps() {
        let mut game = TopDownRacerGame::new();
        game.start(&[player(1, "Solo", 0, CarColor::Red)], &race_opts(0, 2))
            .unwrap();
        assert_eq!(game.phase, RacePhase::Countdown);

        let start_x = game.cars[0].x;
        let start_y = game.cars[0].y;
        game.handle_input(
            PlayerId(1),
            GameInput::TopDownRacer(TopDownRacerInput {
                seq: 1,
                throttle: 1.0,
                steer: 0.0,
            }),
        );

        let mut normal_beeps = 0;
        let mut go_beeps = 0;
        for _ in 0..400 {
            let out = game.tick(1.0 / 120.0);
            for cmd in out.audio_commands {
                match cmd {
                    AudioCommand::CountdownBeep { final_go: false } => normal_beeps += 1,
                    AudioCommand::CountdownBeep { final_go: true } => go_beeps += 1,
                    _ => {}
                }
            }
            if game.phase == RacePhase::Countdown {
                assert_eq!(game.cars[0].x, start_x);
                assert_eq!(game.cars[0].y, start_y);
            } else {
                break;
            }
        }
        assert_eq!(game.phase, RacePhase::Racing);
        assert_eq!(normal_beeps, 3);
        assert_eq!(go_beeps, 1);
    }

    #[test]
    fn throttle_forward_reverse_and_hold_to_drive_coast() {
        let mut game = TopDownRacerGame::new();
        game.start(&[player(1, "Solo", 0, CarColor::Cyan)], &race_opts(0, 2))
            .unwrap();
        skip_countdown(&mut game);

        // Full forward throttle accelerates cleanly
        game.handle_input(
            PlayerId(1),
            GameInput::TopDownRacer(TopDownRacerInput {
                seq: 1,
                throttle: 1.0,
                steer: 0.0,
            }),
        );
        for _ in 0..120 {
            game.tick(1.0 / 120.0);
        }
        let fwd_speed = game.cars[0].signed_speed;
        assert!(
            fwd_speed > 0.30,
            "car should accelerate forward, got {fwd_speed}"
        );

        // Release throttle (hold-to-drive spring-back) coasts smoothly toward 0
        game.handle_input(
            PlayerId(1),
            GameInput::TopDownRacer(TopDownRacerInput {
                seq: 2,
                throttle: 0.0,
                steer: 0.0,
            }),
        );
        for _ in 0..180 {
            game.tick(1.0 / 120.0);
        }
        assert!(
            game.cars[0].signed_speed.abs() < 0.05,
            "car should coast nearly to stop when throttle released, got {}",
            game.cars[0].signed_speed
        );

        // Reverse throttle drives backwards
        game.handle_input(
            PlayerId(1),
            GameInput::TopDownRacer(TopDownRacerInput {
                seq: 3,
                throttle: -1.0,
                steer: 0.0,
            }),
        );
        for _ in 0..90 {
            game.tick(1.0 / 120.0);
        }
        assert!(
            game.cars[0].signed_speed < -0.10,
            "car should reverse, got {}",
            game.cars[0].signed_speed
        );
    }

    #[test]
    fn off_track_grass_slows_car_compared_to_asphalt() {
        let mut game = TopDownRacerGame::new();
        game.start(&[player(1, "Solo", 0, CarColor::Green)], &race_opts(0, 2))
            .unwrap();
        skip_countdown(&mut game);

        // Place car dead-center in the infield grass of Sunset Oval (0.0, 0.0)
        game.cars[0].x = 0.0;
        game.cars[0].y = 0.0;
        game.cars[0].heading = 0.0;
        game.handle_input(
            PlayerId(1),
            GameInput::TopDownRacer(TopDownRacerInput {
                seq: 1,
                throttle: 1.0,
                steer: 0.0,
            }),
        );
        for _ in 0..180 {
            game.tick(1.0 / 120.0);
        }
        assert!(!game.cars[0].on_track);
        assert!(
            game.cars[0].signed_speed <= MAX_FWD_SPEED * GRASS_SPEED_MULT + 0.02,
            "grass should cap speed around {:.3}, got {:.3}",
            MAX_FWD_SPEED * GRASS_SPEED_MULT,
            game.cars[0].signed_speed
        );
    }

    #[test]
    fn car_to_car_bumping_separates_and_emits_audio() {
        let mut game = TopDownRacerGame::new();
        game.start(
            &[
                player(1, "P1", 0, CarColor::Red),
                player(2, "P2", 1, CarColor::Yellow),
            ],
            &race_opts(0, 2),
        )
        .unwrap();
        skip_countdown(&mut game);

        // Place cars overlapping head-on
        game.cars[0].x = -0.01;
        game.cars[0].y = 0.35;
        game.cars[0].vx = 0.4;
        game.cars[0].vy = 0.0;
        game.cars[1].x = 0.01;
        game.cars[1].y = 0.35;
        game.cars[1].vx = -0.4;
        game.cars[1].vy = 0.0;

        let out = game.tick(1.0 / 120.0);
        let dist = ((game.cars[1].x - game.cars[0].x).powi(2)
            + (game.cars[1].y - game.cars[0].y).powi(2))
        .sqrt();
        assert!(
            dist >= CAR_RADIUS * 1.95,
            "cars should separate after bump, dist={dist}"
        );
        assert!(
            out.audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::CarBump { .. })),
            "expected CarBump audio command"
        );
    }

    #[test]
    fn checkpoints_prevent_cheating_and_time_trial_finishes_full_lap() {
        let mut game = TopDownRacerGame::new();
        game.start(&[player(1, "Dietmar", 0, CarColor::Red)], &race_opts(0, 1))
            .unwrap();
        skip_countdown(&mut game);

        // Teleporting back & forth across start/finish without checkpoints must NOT finish lap
        let start_pt = game.track.points[game.track.start_index];
        game.cars[0].x = start_pt.x;
        game.cars[0].y = start_pt.y;
        game.tick(1.0 / 120.0);
        assert_eq!(game.cars[0].lap, 1);
        assert!(!game.cars[0].finished);

        // Follow the full track loop smoothly around Sunset Oval (1 lap)
        let n = game.track.points.len();
        let mut finished = None;
        for step in 0..=n {
            let idx = (game.track.start_index + step) % n;
            let p = game.track.points[idx];
            game.cars[0].x = p.x;
            game.cars[0].y = p.y;
            let out = game.tick(0.05);
            if out.finished.is_some() {
                finished = out.finished;
                break;
            }
        }
        let outcome = finished.expect("1-lap Time Trial should finish after full loop");
        assert_eq!(outcome.winner_name.as_deref(), Some("Dietmar"));
        assert!(
            outcome.summary.contains("Best Lap:"),
            "Time Trial summary should include Best Lap: {}",
            outcome.summary
        );
    }
}
