use crate::games::{AudioCommand, GameTickOutput, Minigame, PlayerSlot};
use protocol::{
    AirHockeyHudState, AirHockeyImpactEffect, AirHockeyImpactKind, AirHockeyInput,
    AirHockeyRenderState, GameHudSnapshot, GameId, GameInput, GameOptionKind, GameOptionSpec,
    GameOptionValue, GameRenderSnapshot, MatchOutcome, MatchPhase, MinigameMetadata, ObstacleShape,
    ObstacleSnapshot, PlayerId, Side, TouchLayoutSpec,
};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, VecDeque};
use std::f32::consts::TAU;

pub const OPT_MATCH_DURATION: &str = "match_duration_secs";
pub const OPT_OBSTACLE_COUNT: &str = "obstacle_count";

/// Logical rink coordinates: X in [-1.0, 1.0] (width 2.0), Y in [-0.5, 0.5] (height 1.0).
pub const RINK_HALF_W: f32 = 1.0;
pub const RINK_HALF_H: f32 = 0.5;
pub const GOAL_HALF_H: f32 = 0.18;

pub const PUCK_RADIUS: f32 = 0.042;
pub const MALLET_RADIUS: f32 = 0.072;
pub const OBSTACLE_RADIUS: f32 = 0.062;

pub const MAX_PUCK_SPEED: f32 = 3.2;
pub const MAX_MALLET_SPEED: f32 = 4.4;
/// Exponential pursuit time constant (~1 phone frame at 60 Hz) so mallet
/// velocity stays smooth across physics substeps instead of spiking.
const MALLET_TRACK_TAU: f32 = 0.018;
pub const PUCK_AIR_DAMPING: f32 = 0.20; // silky air-table drag per second
pub const RESTITUTION_WALL: f32 = 0.92;
pub const RESTITUTION_MALLET_REBOUND: f32 = 0.88;
pub const RESTITUTION_OBSTACLE: f32 = 0.95;
pub const GOAL_PAUSE_SECS: f32 = 1.2;

const OBSTACLE_ZONE_MAX_X: f32 = 0.68;
const MAX_PUCK_TRAIL_POINTS: usize = 12;
const PUCK_TRAIL_SAMPLE_SECS: f32 = 0.010;
const MAX_IMPACT_EFFECTS: usize = 10;

#[derive(Debug, Clone, Copy)]
struct Vec2 {
    x: f32,
    y: f32,
}

impl Vec2 {
    const ZERO: Self = Self { x: 0.0, y: 0.0 };

    fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y)
    }

    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }

    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s)
    }

    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y
    }

    fn len_sq(self) -> f32 {
        self.dot(self)
    }

    fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    fn normalized(self) -> Self {
        let l = self.len();
        if l > 1e-6 {
            self.scale(1.0 / l)
        } else {
            Self::new(1.0, 0.0)
        }
    }

    fn rotate(self, angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(self.x * c - self.y * s, self.x * s + self.y * c)
    }
}

#[derive(Debug, Clone)]
struct Mallet {
    player_id: PlayerId,
    name: String,
    side: Side,
    pos: Vec2,
    vel: Vec2,
    target: Vec2,
}

impl Mallet {
    fn new(player_id: PlayerId, name: String, side: Side) -> Self {
        let home = match side {
            Side::Left => Vec2::new(-0.65, 0.0),
            Side::Right => Vec2::new(0.65, 0.0),
        };
        Self {
            player_id,
            name,
            side,
            pos: home,
            vel: Vec2::ZERO,
            target: home,
        }
    }

    /// Strictly clamps a point to the mallet's own half (never crossing `x = 0.0`)
    /// and inside the top/bottom/end rails.
    fn clamp_to_half(side: Side, p: Vec2) -> Vec2 {
        let (min_x, max_x) = match side {
            Side::Left => (-RINK_HALF_W + MALLET_RADIUS, -MALLET_RADIUS),
            Side::Right => (MALLET_RADIUS, RINK_HALF_W - MALLET_RADIUS),
        };
        let min_y = -RINK_HALF_H + MALLET_RADIUS;
        let max_y = RINK_HALF_H - MALLET_RADIUS;
        Vec2::new(p.x.clamp(min_x, max_x), p.y.clamp(min_y, max_y))
    }

    /// Maps normalized mobile touch-pad coordinates `[0.0..=1.0]` to this
    /// mallet's own rink half.
    fn set_target_normalized(&mut self, norm_x: f32, norm_y: f32) {
        let nx = norm_x.clamp(0.0, 1.0);
        let ny = norm_y.clamp(0.0, 1.0);
        let (min_x, max_x) = match self.side {
            Side::Left => (-RINK_HALF_W + MALLET_RADIUS, -MALLET_RADIUS),
            Side::Right => (MALLET_RADIUS, RINK_HALF_W - MALLET_RADIUS),
        };
        let min_y = -RINK_HALF_H + MALLET_RADIUS;
        let max_y = RINK_HALF_H - MALLET_RADIUS;
        let raw = Vec2::new(min_x + nx * (max_x - min_x), min_y + ny * (max_y - min_y));
        self.target = Self::clamp_to_half(self.side, raw);
    }

    /// Directly sets a world target, strictly clamped to the mallet's own half.
    #[cfg(test)]
    fn set_target_world(&mut self, x: f32, y: f32) {
        self.target = Self::clamp_to_half(self.side, Vec2::new(x, y));
    }
}

#[derive(Debug, Clone)]
struct MovingObstacle {
    pos: Vec2,
    vel: Vec2,
    radius: f32,
    angle: f32,
    angular_vel: f32,
    shape: ObstacleShape,
    hit_flash: f32,
}

impl MovingObstacle {
    fn snapshot(&self) -> ObstacleSnapshot {
        ObstacleSnapshot {
            x: self.pos.x,
            y: self.pos.y,
            radius: self.radius,
            angle: self.angle,
            shape: self.shape,
            hit_flash: self.hit_flash,
        }
    }
}

pub struct AirHockeyGame {
    puck_pos: Vec2,
    puck_vel: Vec2,
    left: Mallet,
    right: Mallet,
    obstacles: Vec<MovingObstacle>,
    puck_trail: VecDeque<(f32, f32)>,
    trail_accum_secs: f32,
    impacts: Vec<AirHockeyImpactEffect>,
    shake_intensity: f32,
    goal_flash_side: Option<Side>,
    last_hit_side: Option<Side>,
    match_elapsed_secs: f32,
    last_countdown_sec: Option<u8>,
    pending_puck_drop_audio: bool,
    score_left: u8,
    score_right: u8,
    remaining_secs: f32,
    goal_pause_secs: f32,
    phase: MatchPhase,
    seed: u64,
}

impl Default for AirHockeyGame {
    fn default() -> Self {
        Self::new()
    }
}

impl AirHockeyGame {
    pub fn new() -> Self {
        Self::with_seed(0xC00C_DEC1_u64)
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            puck_pos: Vec2::ZERO,
            puck_vel: Vec2::ZERO,
            left: Mallet::new(PlayerId(1), "Left".into(), Side::Left),
            right: Mallet::new(PlayerId(2), "Right".into(), Side::Right),
            obstacles: Vec::new(),
            puck_trail: VecDeque::with_capacity(MAX_PUCK_TRAIL_POINTS),
            trail_accum_secs: 0.0,
            impacts: Vec::with_capacity(MAX_IMPACT_EFFECTS),
            shake_intensity: 0.0,
            goal_flash_side: None,
            last_hit_side: None,
            match_elapsed_secs: 0.0,
            last_countdown_sec: None,
            pending_puck_drop_audio: false,
            score_left: 0,
            score_right: 0,
            remaining_secs: 120.0,
            goal_pause_secs: 0.0,
            phase: MatchPhase::Playing,
            seed,
        }
    }

    pub fn option_schema_static() -> Vec<GameOptionSpec> {
        vec![
            GameOptionSpec {
                key: OPT_MATCH_DURATION.into(),
                label: "Match Duration".into(),
                description: "Total play time before the buzzer".into(),
                kind: GameOptionKind::IntRange {
                    min: 30,
                    max: 600,
                    step: 30,
                    default: 120,
                    unit: "s".into(),
                },
            },
            GameOptionSpec {
                key: OPT_OBSTACLE_COUNT.into(),
                label: "Moving Obstacles".into(),
                description: "Drifting triangles, circles & squares (0 disables)".into(),
                kind: GameOptionKind::IntRange {
                    min: 0,
                    max: 8,
                    step: 1,
                    default: 3,
                    unit: "".into(),
                },
            },
        ]
    }

    pub fn metadata_static() -> MinigameMetadata {
        MinigameMetadata {
            id: GameId::AirHockey,
            name: "Air Hockey".into(),
            description: "Fast-paced 2-player neon air hockey with metallic puck physics and drifting obstacles.".into(),
            min_players: 2,
            max_players: 2,
            options: Self::option_schema_static(),
            hud_hint: "Drag anywhere on your pad to strike the puck. Watch the TV!".into(),
        }
    }

    fn spawn_obstacles(&mut self, count: usize) {
        self.obstacles.clear();
        if count == 0 {
            return;
        }
        let mut rng = StdRng::seed_from_u64(self.seed ^ (count as u64).wrapping_mul(0x9E37_79B9));
        let shapes = [
            ObstacleShape::Triangle,
            ObstacleShape::Circle,
            ObstacleShape::Square,
        ];

        for i in 0..count {
            let shape = shapes[i % shapes.len()];
            let mut chosen = Vec2::new(0.0, 0.25);

            // Place non-overlapping obstacles outside center faceoff circle and goal strips.
            for attempt in 0..128 {
                let x = rng.random_range(-0.52_f32..=0.52_f32);
                let y = rng.random_range(-0.36_f32..=0.36_f32);
                let candidate = Vec2::new(x, y);
                let clear_center = candidate.len() > (OBSTACLE_RADIUS + PUCK_RADIUS + 0.10);
                let clear_others = self
                    .obstacles
                    .iter()
                    .all(|o| candidate.sub(o.pos).len() > (OBSTACLE_RADIUS * 2.0 + 0.04));
                if clear_center && clear_others {
                    chosen = candidate;
                    break;
                }
                if attempt == 127 {
                    // Deterministic fallback ring
                    let angle = (i as f32 / count as f32) * TAU;
                    chosen = Vec2::new(angle.cos() * 0.34, angle.sin() * 0.26);
                }
            }

            let drift_angle = rng.random_range(0.0_f32..TAU);
            let speed = rng.random_range(0.13_f32..=0.22_f32);
            let angular_vel = match shape {
                ObstacleShape::Circle => 0.0,
                _ => rng.random_range(-0.9_f32..=0.9_f32),
            };

            self.obstacles.push(MovingObstacle {
                pos: chosen,
                vel: Vec2::new(drift_angle.cos() * speed, drift_angle.sin() * speed),
                radius: OBSTACLE_RADIUS,
                angle: rng.random_range(0.0_f32..TAU),
                angular_vel,
                shape,
                hit_flash: 0.0,
            });
        }
    }

    fn reset_puck(&mut self, serve_to: Option<Side>) {
        self.puck_pos = match serve_to {
            Some(Side::Left) => Vec2::new(-0.18, 0.0),
            Some(Side::Right) => Vec2::new(0.18, 0.0),
            None => Vec2::ZERO,
        };
        self.puck_vel = Vec2::ZERO;
        self.puck_trail.clear();
        self.trail_accum_secs = 0.0;
        self.last_hit_side = None;
    }

    fn push_impact(impacts: &mut Vec<AirHockeyImpactEffect>, effect: AirHockeyImpactEffect) {
        if impacts.len() >= MAX_IMPACT_EFFECTS {
            impacts.remove(0);
        }
        impacts.push(effect);
    }

    fn build_outcome(&self) -> MatchOutcome {
        if self.score_left > self.score_right {
            MatchOutcome {
                winner_name: Some(self.left.name.clone()),
                summary: format!(
                    "{} wins {}-{}!",
                    self.left.name, self.score_left, self.score_right
                ),
            }
        } else if self.score_right > self.score_left {
            MatchOutcome {
                winner_name: Some(self.right.name.clone()),
                summary: format!(
                    "{} wins {}-{}!",
                    self.right.name, self.score_right, self.score_left
                ),
            }
        } else {
            MatchOutcome {
                winner_name: None,
                summary: format!("Draw {}-{}!", self.score_left, self.score_right),
            }
        }
    }

    fn step_mallet(mallet: &mut Mallet, dt: f32) {
        let clamped_target = Mallet::clamp_to_half(mallet.side, mallet.target);
        let delta = clamped_target.sub(mallet.pos);
        let mut desired_vel = delta.scale(1.0 / MALLET_TRACK_TAU);
        cap_speed(&mut desired_vel, MAX_MALLET_SPEED);

        let mut next_pos = mallet.pos.add(desired_vel.scale(dt));
        // Avoid overshooting the target on tiny remaining distances.
        if delta.dot(clamped_target.sub(next_pos)) < 0.0 {
            next_pos = clamped_target;
        }
        let next_pos = Mallet::clamp_to_half(mallet.side, next_pos);
        mallet.vel = if dt > 1e-6 {
            next_pos.sub(mallet.pos).scale(1.0 / dt)
        } else {
            Vec2::ZERO
        };
        mallet.pos = next_pos;
    }

    fn step_obstacles(&mut self, dt: f32) {
        for obs in &mut self.obstacles {
            obs.pos = obs.pos.add(obs.vel.scale(dt));
            obs.angle = (obs.angle + obs.angular_vel * dt).rem_euclid(TAU);
            obs.hit_flash = (obs.hit_flash - dt * 4.0).max(0.0);

            let max_x = OBSTACLE_ZONE_MAX_X - obs.radius;
            let max_y = RINK_HALF_H - obs.radius - 0.02;

            if obs.pos.x < -max_x {
                obs.pos.x = -max_x;
                obs.vel.x = obs.vel.x.abs();
            } else if obs.pos.x > max_x {
                obs.pos.x = max_x;
                obs.vel.x = -obs.vel.x.abs();
            }

            if obs.pos.y < -max_y {
                obs.pos.y = -max_y;
                obs.vel.y = obs.vel.y.abs();
            } else if obs.pos.y > max_y {
                obs.pos.y = max_y;
                obs.vel.y = -obs.vel.y.abs();
            }
        }

        // Gentle elastic separation between pairs of moving obstacles.
        let n = self.obstacles.len();
        for i in 0..n {
            for j in (i + 1)..n {
                let d = self.obstacles[j].pos.sub(self.obstacles[i].pos);
                let min_dist = self.obstacles[i].radius + self.obstacles[j].radius;
                let dist = d.len();
                if dist < min_dist && dist > 1e-5 {
                    let normal = d.scale(1.0 / dist);
                    let overlap = (min_dist - dist) * 0.5;
                    self.obstacles[i].pos = self.obstacles[i].pos.sub(normal.scale(overlap));
                    self.obstacles[j].pos = self.obstacles[j].pos.add(normal.scale(overlap));

                    let rel_v = self.obstacles[j].vel.sub(self.obstacles[i].vel);
                    let vn = rel_v.dot(normal);
                    if vn < 0.0 {
                        let impulse = normal.scale(vn);
                        self.obstacles[i].vel = self.obstacles[i].vel.add(impulse);
                        self.obstacles[j].vel = self.obstacles[j].vel.sub(impulse);
                    }
                }
            }
        }
    }

    /// Applies realistic mallet-to-puck collision response:
    /// - Gentle pushes on a stationary puck accelerate smoothly at 1.0x pusher speed.
    /// - Fast strikes add progressive arcade elasticity (up to 1.38x) for crisp shots.
    /// - Fast incoming pucks rebound crisply off stationary mallets (~0.88 restitution),
    ///   while very slow pucks can be cleanly trapped/controlled.
    #[allow(clippy::too_many_arguments)]
    fn apply_mallet_collision_impulse(
        puck_vel: &mut Vec2,
        mallet_vel: Vec2,
        normal: Vec2,
        contact_pos: Vec2,
        side: Side,
        audio: &mut Vec<AudioCommand>,
        impacts: &mut Vec<AirHockeyImpactEffect>,
        shake_intensity: &mut f32,
        last_hit_side: &mut Option<Side>,
    ) -> bool {
        let vp_n = puck_vel.dot(normal);
        let vm_n = mallet_vel.dot(normal);
        let closing = vm_n - vp_n;
        if closing <= 0.0 {
            return false;
        }

        // Rebound component when puck is moving into the mallet (tapers to 0 at trapping speeds).
        let incoming_puck = (-vp_n).max(0.0);
        let e_rebound = smoothstep(0.06, 0.35, incoming_puck) * RESTITUTION_MALLET_REBOUND;

        // Active push transfer: 1.0x pusher speed on gentle pushes, smoothly ramping up on hard slaps.
        let push_speed = vm_n.max(0.0);
        let strike_boost = smoothstep(0.65, 2.6, push_speed) * 0.38;
        let k_push = 1.0 + strike_boost;

        let new_vp_n = (k_push * push_speed + e_rebound * incoming_puck).max(vm_n);

        // Preserve tangential glide with gentle surface friction coupling from mallet motion.
        let vp_t = puck_vel.sub(normal.scale(vp_n));
        let vm_t = mallet_vel.sub(normal.scale(vm_n));
        let new_vp_t = vp_t.add(vm_t.sub(vp_t).scale(0.12));

        *puck_vel = new_vp_t.add(normal.scale(new_vp_n));
        cap_speed(puck_vel, MAX_PUCK_SPEED);
        *last_hit_side = Some(side);

        if closing > 0.08 {
            let intensity = (closing / MAX_PUCK_SPEED).clamp(0.06, 1.0);
            emit_impact(
                audio,
                AudioCommand::PuckMalletImpact {
                    intensity,
                    pan: contact_pos.x.clamp(-1.0, 1.0),
                },
            );
            if closing > 0.16 {
                Self::push_impact(
                    impacts,
                    AirHockeyImpactEffect {
                        x: contact_pos.x,
                        y: contact_pos.y,
                        nx: normal.x,
                        ny: normal.y,
                        age: 0.0,
                        max_age: 0.24 + intensity * 0.16,
                        intensity,
                        kind: AirHockeyImpactKind::Mallet,
                        color_side: Some(side),
                    },
                );
            }
            if intensity > 0.72 {
                *shake_intensity = shake_intensity.max(0.42 + (intensity - 0.72) * 1.1);
            }
        }
        true
    }

    /// Resolves continuous swept collision between moving puck and moving mallet
    /// within a single substep `[0, sub_dt]` to guarantee zero tunneling.
    #[allow(clippy::too_many_arguments)]
    fn resolve_puck_mallet_swept(
        puck_prev: Vec2,
        puck_pos: &mut Vec2,
        puck_vel: &mut Vec2,
        mallet_prev: Vec2,
        mallet_curr: Vec2,
        mallet_vel: Vec2,
        side: Side,
        sub_dt: f32,
        audio: &mut Vec<AudioCommand>,
        impacts: &mut Vec<AirHockeyImpactEffect>,
        shake_intensity: &mut f32,
        last_hit_side: &mut Option<Side>,
    ) {
        let combined_r = PUCK_RADIUS + MALLET_RADIUS;
        let dp = puck_prev.sub(mallet_prev);
        let rv = puck_vel.sub(mallet_vel);

        if let Some(toi) = swept_circle_toi(dp, rv, combined_r, sub_dt) {
            let m_at_toi = mallet_prev.add(mallet_vel.scale(toi));
            let p_at_toi = puck_prev.add(puck_vel.scale(toi));
            let contact_normal = p_at_toi.sub(m_at_toi).normalized();
            let contact_pt = m_at_toi.add(contact_normal.scale(MALLET_RADIUS));

            if Self::apply_mallet_collision_impulse(
                puck_vel,
                mallet_vel,
                contact_normal,
                contact_pt,
                side,
                audio,
                impacts,
                shake_intensity,
                last_hit_side,
            ) {
                let rem_dt = (sub_dt - toi).max(0.0);
                *puck_pos = m_at_toi
                    .add(contact_normal.scale(combined_r + 1e-4))
                    .add(puck_vel.scale(rem_dt));
                return;
            }
        }

        // Fallback static penetration check against end-of-substep positions (resting/gentle push).
        let diff = puck_pos.sub(mallet_curr);
        let dist = diff.len();
        if dist < combined_r {
            let normal = if dist > 1e-6 {
                diff.scale(1.0 / dist)
            } else {
                Vec2::new(1.0, 0.0)
            };
            *puck_pos = mallet_curr.add(normal.scale(combined_r + 1e-4));
            let contact_pt = mallet_curr.add(normal.scale(MALLET_RADIUS));
            Self::apply_mallet_collision_impulse(
                puck_vel,
                mallet_vel,
                normal,
                contact_pt,
                side,
                audio,
                impacts,
                shake_intensity,
                last_hit_side,
            );
        }
    }

    fn resolve_puck_obstacles(&mut self, audio: &mut Vec<AudioCommand>) {
        for obs in &mut self.obstacles {
            let hit = match obs.shape {
                ObstacleShape::Circle => {
                    collide_circle_circle(self.puck_pos, PUCK_RADIUS, obs.pos, obs.radius)
                }
                ObstacleShape::Square => collide_circle_obb(
                    self.puck_pos,
                    PUCK_RADIUS,
                    obs.pos,
                    obs.radius * 0.88,
                    obs.angle,
                ),
                ObstacleShape::Triangle => collide_circle_triangle(
                    self.puck_pos,
                    PUCK_RADIUS,
                    obs.pos,
                    obs.radius * 1.12,
                    obs.angle,
                ),
            };

            if let Some((normal, penetration)) = hit {
                self.puck_pos = self.puck_pos.add(normal.scale(penetration + 1e-4));
                let rel_v = self.puck_vel.sub(obs.vel);
                let vn = rel_v.dot(normal);
                if vn < 0.0 {
                    let impact_speed = -vn;
                    self.puck_vel = self
                        .puck_vel
                        .sub(normal.scale((1.0 + RESTITUTION_OBSTACLE) * vn));
                    cap_speed(&mut self.puck_vel, MAX_PUCK_SPEED);
                    let intensity = (impact_speed / MAX_PUCK_SPEED).clamp(0.08, 1.0);
                    obs.hit_flash = 1.0;
                    let contact_pt = self.puck_pos.sub(normal.scale(PUCK_RADIUS));
                    Self::push_impact(
                        &mut self.impacts,
                        AirHockeyImpactEffect {
                            x: contact_pt.x,
                            y: contact_pt.y,
                            nx: normal.x,
                            ny: normal.y,
                            age: 0.0,
                            max_age: 0.28,
                            intensity,
                            kind: AirHockeyImpactKind::Obstacle,
                            color_side: None,
                        },
                    );
                    emit_impact(
                        audio,
                        AudioCommand::PuckObstacleImpact {
                            intensity,
                            pan: self.puck_pos.x.clamp(-1.0, 1.0),
                            shape: obs.shape,
                        },
                    );
                }
            }
        }
    }

    /// Resolves rails, rounded goal-post corners, and detects goals.
    fn resolve_walls_and_goals(&mut self, audio: &mut Vec<AudioCommand>) -> Option<Side> {
        // Top & bottom rails
        let max_y = RINK_HALF_H - PUCK_RADIUS;
        if self.puck_pos.y < -max_y {
            self.puck_pos.y = -max_y;
            let impact = self.puck_vel.y.abs();
            self.puck_vel.y = self.puck_vel.y.abs() * RESTITUTION_WALL;
            if impact > 0.05 {
                let intensity = (impact / MAX_PUCK_SPEED).clamp(0.06, 1.0);
                Self::push_impact(
                    &mut self.impacts,
                    AirHockeyImpactEffect {
                        x: self.puck_pos.x,
                        y: -RINK_HALF_H,
                        nx: 0.0,
                        ny: 1.0,
                        age: 0.0,
                        max_age: 0.22,
                        intensity,
                        kind: AirHockeyImpactKind::Rail,
                        color_side: self.last_hit_side,
                    },
                );
                emit_impact(
                    audio,
                    AudioCommand::PuckRailImpact {
                        intensity,
                        pan: self.puck_pos.x.clamp(-1.0, 1.0),
                    },
                );
            }
        } else if self.puck_pos.y > max_y {
            self.puck_pos.y = max_y;
            let impact = self.puck_vel.y.abs();
            self.puck_vel.y = -self.puck_vel.y.abs() * RESTITUTION_WALL;
            if impact > 0.05 {
                let intensity = (impact / MAX_PUCK_SPEED).clamp(0.06, 1.0);
                Self::push_impact(
                    &mut self.impacts,
                    AirHockeyImpactEffect {
                        x: self.puck_pos.x,
                        y: RINK_HALF_H,
                        nx: 0.0,
                        ny: -1.0,
                        age: 0.0,
                        max_age: 0.22,
                        intensity,
                        kind: AirHockeyImpactKind::Rail,
                        color_side: self.last_hit_side,
                    },
                );
                emit_impact(
                    audio,
                    AudioCommand::PuckRailImpact {
                        intensity,
                        pan: self.puck_pos.x.clamp(-1.0, 1.0),
                    },
                );
            }
        }

        // Goal-post rounded corners at (±RINK_HALF_W, ±GOAL_HALF_H)
        let posts = [
            Vec2::new(-RINK_HALF_W, -GOAL_HALF_H),
            Vec2::new(-RINK_HALF_W, GOAL_HALF_H),
            Vec2::new(RINK_HALF_W, -GOAL_HALF_H),
            Vec2::new(RINK_HALF_W, GOAL_HALF_H),
        ];
        for post in posts {
            if let Some((normal, pen)) =
                collide_circle_circle(self.puck_pos, PUCK_RADIUS, post, 0.012)
            {
                self.puck_pos = self.puck_pos.add(normal.scale(pen + 1e-4));
                let vn = self.puck_vel.dot(normal);
                if vn < 0.0 {
                    let impact = -vn;
                    self.puck_vel = self
                        .puck_vel
                        .sub(normal.scale((1.0 + RESTITUTION_WALL) * vn));
                    let intensity = (impact / MAX_PUCK_SPEED).clamp(0.10, 1.0);
                    Self::push_impact(
                        &mut self.impacts,
                        AirHockeyImpactEffect {
                            x: post.x,
                            y: post.y,
                            nx: normal.x,
                            ny: normal.y,
                            age: 0.0,
                            max_age: 0.34,
                            intensity,
                            kind: AirHockeyImpactKind::GoalPost,
                            color_side: None,
                        },
                    );
                    if intensity > 0.55 {
                        self.shake_intensity = self.shake_intensity.max(0.32);
                    }
                    emit_impact(
                        audio,
                        AudioCommand::PuckPostImpact {
                            intensity,
                            pan: post.x.clamp(-1.0, 1.0),
                        },
                    );
                }
            }
        }

        // Left & right walls (outside goal opening) or goal detection (inside opening)
        let in_goal_mouth = self.puck_pos.y.abs() < (GOAL_HALF_H - PUCK_RADIUS * 0.25);
        let max_x = RINK_HALF_W - PUCK_RADIUS;

        if self.puck_pos.x < -max_x {
            if in_goal_mouth {
                if self.puck_pos.x < -(RINK_HALF_W + PUCK_RADIUS * 0.6) {
                    return Some(Side::Right); // Right player scored in left goal
                }
            } else {
                self.puck_pos.x = -max_x;
                let impact = self.puck_vel.x.abs();
                self.puck_vel.x = self.puck_vel.x.abs() * RESTITUTION_WALL;
                if impact > 0.05 {
                    let intensity = (impact / MAX_PUCK_SPEED).clamp(0.06, 1.0);
                    Self::push_impact(
                        &mut self.impacts,
                        AirHockeyImpactEffect {
                            x: -RINK_HALF_W,
                            y: self.puck_pos.y,
                            nx: 1.0,
                            ny: 0.0,
                            age: 0.0,
                            max_age: 0.22,
                            intensity,
                            kind: AirHockeyImpactKind::Rail,
                            color_side: self.last_hit_side,
                        },
                    );
                    emit_impact(
                        audio,
                        AudioCommand::PuckRailImpact {
                            intensity,
                            pan: -1.0,
                        },
                    );
                }
            }
        } else if self.puck_pos.x > max_x {
            if in_goal_mouth {
                if self.puck_pos.x > (RINK_HALF_W + PUCK_RADIUS * 0.6) {
                    return Some(Side::Left); // Left player scored in right goal
                }
            } else {
                self.puck_pos.x = max_x;
                let impact = self.puck_vel.x.abs();
                self.puck_vel.x = -self.puck_vel.x.abs() * RESTITUTION_WALL;
                if impact > 0.05 {
                    let intensity = (impact / MAX_PUCK_SPEED).clamp(0.06, 1.0);
                    Self::push_impact(
                        &mut self.impacts,
                        AirHockeyImpactEffect {
                            x: RINK_HALF_W,
                            y: self.puck_pos.y,
                            nx: -1.0,
                            ny: 0.0,
                            age: 0.0,
                            max_age: 0.22,
                            intensity,
                            kind: AirHockeyImpactKind::Rail,
                            color_side: self.last_hit_side,
                        },
                    );
                    emit_impact(
                        audio,
                        AudioCommand::PuckRailImpact {
                            intensity,
                            pan: 1.0,
                        },
                    );
                }
            }
        }

        None
    }
}

impl Minigame for AirHockeyGame {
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
        let side = if seat == 0 { Side::Left } else { Side::Right };
        TouchLayoutSpec::AirHockeyPad { side }
    }

    fn start(
        &mut self,
        players: &[PlayerSlot],
        opts: &BTreeMap<String, GameOptionValue>,
    ) -> Result<(), String> {
        if players.len() != 2 {
            return Err("Air Hockey requires exactly 2 players".into());
        }
        self.validate_options(opts)?;

        let duration = match opts.get(OPT_MATCH_DURATION) {
            Some(GameOptionValue::Int(secs)) => *secs as f32,
            _ => 120.0,
        };
        let obstacle_count = match opts.get(OPT_OBSTACLE_COUNT) {
            Some(GameOptionValue::Int(n)) => (*n).max(0) as usize,
            _ => 3,
        };

        self.left = Mallet::new(players[0].id, players[0].name.clone(), Side::Left);
        self.right = Mallet::new(players[1].id, players[1].name.clone(), Side::Right);
        self.score_left = 0;
        self.score_right = 0;
        self.remaining_secs = duration;
        self.goal_pause_secs = 0.0;
        self.phase = MatchPhase::Playing;
        self.impacts.clear();
        self.shake_intensity = 0.0;
        self.goal_flash_side = None;
        self.last_hit_side = None;
        self.match_elapsed_secs = 0.0;
        self.last_countdown_sec = None;
        self.pending_puck_drop_audio = true;
        self.reset_puck(None);
        self.spawn_obstacles(obstacle_count);
        Ok(())
    }

    fn handle_input(&mut self, player_id: PlayerId, input: GameInput) {
        if let GameInput::AirHockey(AirHockeyInput { x, y, touching, .. }) = input {
            if !touching {
                return;
            }
            if player_id == self.left.player_id {
                self.left.set_target_normalized(x, y);
            } else if player_id == self.right.player_id {
                self.right.set_target_normalized(x, y);
            }
        }
    }

    fn tick(&mut self, dt_secs: f32) -> GameTickOutput {
        let mut out = GameTickOutput::default();
        if self.phase == MatchPhase::Finished || dt_secs <= 0.0 {
            return out;
        }

        self.match_elapsed_secs += dt_secs;
        self.shake_intensity = (self.shake_intensity - dt_secs * 5.5).max(0.0);
        for imp in &mut self.impacts {
            imp.age += dt_secs;
        }
        self.impacts.retain(|imp| imp.age < imp.max_age);

        if self.pending_puck_drop_audio {
            self.pending_puck_drop_audio = false;
            out.audio_commands.push(AudioCommand::PuckDrop);
        }

        // Handle post-goal faceoff pause (mallets can still position, timer paused).
        if self.phase == MatchPhase::GoalPause {
            Self::step_mallet(&mut self.left, dt_secs);
            Self::step_mallet(&mut self.right, dt_secs);
            self.step_obstacles(dt_secs);
            self.goal_pause_secs -= dt_secs;
            if self.goal_pause_secs <= 0.0 {
                self.goal_pause_secs = 0.0;
                self.goal_flash_side = None;
                self.phase = MatchPhase::Playing;
                out.audio_commands.push(AudioCommand::PuckDrop);
            }
            out.audio_commands.push(AudioCommand::MalletMotion {
                left_speed: self.left.vel.len(),
                right_speed: self.right.vel.len(),
            });
            out.audio_commands.push(AudioCommand::PuckGlide {
                speed: 0.0,
                pan: 0.0,
            });
            return out;
        }

        // Match countdown timer
        self.remaining_secs = (self.remaining_secs - dt_secs).max(0.0);
        if self.remaining_secs <= 0.0 {
            self.phase = MatchPhase::Finished;
            let outcome = self.build_outcome();
            out.audio_commands.push(AudioCommand::SilenceContinuous);
            out.audio_commands.push(AudioCommand::AirHockeyBuzzer);
            out.finished = Some(outcome);
            return out;
        }

        // Final-10-seconds countdown ticks
        let ceil_sec = self.remaining_secs.ceil() as u32;
        if (1..=10).contains(&ceil_sec) && self.last_countdown_sec != Some(ceil_sec as u8) {
            self.last_countdown_sec = Some(ceil_sec as u8);
            out.audio_commands.push(AudioCommand::CountdownTick {
                urgent: ceil_sec <= 3,
            });
        }

        // Adaptive sub-stepping prevents tunneling even on extreme velocity spikes.
        let max_rel_speed = self.puck_vel.len() + MAX_MALLET_SPEED;
        let max_travel = max_rel_speed * dt_secs;
        let substeps = ((max_travel / (0.25 * PUCK_RADIUS)).ceil() as usize).clamp(4, 24);
        let sub_dt = dt_secs / substeps as f32;

        for _ in 0..substeps {
            let left_prev = self.left.pos;
            let right_prev = self.right.pos;

            Self::step_mallet(&mut self.left, sub_dt);
            Self::step_mallet(&mut self.right, sub_dt);
            self.step_obstacles(sub_dt);

            // Apply gentle air-table drag & cap puck velocity
            let drag = (1.0 - PUCK_AIR_DAMPING * sub_dt).max(0.0);
            self.puck_vel = self.puck_vel.scale(drag);
            cap_speed(&mut self.puck_vel, MAX_PUCK_SPEED);

            // Advance puck, then run swept puck-vs-mallet resolution against both mallets.
            let puck_prev = self.puck_pos;
            self.puck_pos = self.puck_pos.add(self.puck_vel.scale(sub_dt));

            Self::resolve_puck_mallet_swept(
                puck_prev,
                &mut self.puck_pos,
                &mut self.puck_vel,
                left_prev,
                self.left.pos,
                self.left.vel,
                Side::Left,
                sub_dt,
                &mut out.audio_commands,
                &mut self.impacts,
                &mut self.shake_intensity,
                &mut self.last_hit_side,
            );
            Self::resolve_puck_mallet_swept(
                puck_prev,
                &mut self.puck_pos,
                &mut self.puck_vel,
                right_prev,
                self.right.pos,
                self.right.vel,
                Side::Right,
                sub_dt,
                &mut out.audio_commands,
                &mut self.impacts,
                &mut self.shake_intensity,
                &mut self.last_hit_side,
            );

            // Obstacles & rails/goals
            self.resolve_puck_obstacles(&mut out.audio_commands);
            if let Some(scorer) = self.resolve_walls_and_goals(&mut out.audio_commands) {
                let goal_x = match scorer {
                    Side::Left => RINK_HALF_W,
                    Side::Right => -RINK_HALF_W,
                };
                let goal_nx = match scorer {
                    Side::Left => -1.0,
                    Side::Right => 1.0,
                };
                let goal_y = self.puck_pos.y.clamp(-GOAL_HALF_H, GOAL_HALF_H);
                Self::push_impact(
                    &mut self.impacts,
                    AirHockeyImpactEffect {
                        x: goal_x,
                        y: goal_y,
                        nx: goal_nx,
                        ny: 0.0,
                        age: 0.0,
                        max_age: 0.90,
                        intensity: 1.0,
                        kind: AirHockeyImpactKind::Goal,
                        color_side: Some(scorer),
                    },
                );
                self.shake_intensity = 1.0;
                self.goal_flash_side = Some(scorer);
                match scorer {
                    Side::Left => self.score_left = self.score_left.saturating_add(1),
                    Side::Right => self.score_right = self.score_right.saturating_add(1),
                }
                out.audio_commands
                    .push(AudioCommand::GoalScored { side: scorer });
                let serve_to = match scorer {
                    Side::Left => Some(Side::Right),
                    Side::Right => Some(Side::Left),
                };
                self.reset_puck(serve_to);
                self.phase = MatchPhase::GoalPause;
                self.goal_pause_secs = GOAL_PAUSE_SECS;
                break;
            }
        }

        // Sample puck comet trail
        if self.phase == MatchPhase::Playing {
            self.trail_accum_secs += dt_secs;
            if self.trail_accum_secs >= PUCK_TRAIL_SAMPLE_SECS {
                self.trail_accum_secs = 0.0;
                if self.puck_vel.len() > 0.12 {
                    if self.puck_trail.len() >= MAX_PUCK_TRAIL_POINTS {
                        self.puck_trail.pop_front();
                    }
                    self.puck_trail
                        .push_back((self.puck_pos.x, self.puck_pos.y));
                } else if !self.puck_trail.is_empty() {
                    self.puck_trail.pop_front();
                }
            }
        }

        out.audio_commands.push(AudioCommand::MalletMotion {
            left_speed: self.left.vel.len(),
            right_speed: self.right.vel.len(),
        });
        out.audio_commands.push(AudioCommand::PuckGlide {
            speed: self.puck_vel.len(),
            pan: self.puck_pos.x.clamp(-1.0, 1.0),
        });

        out
    }

    fn hud_snapshot(&self) -> GameHudSnapshot {
        GameHudSnapshot::AirHockey(AirHockeyHudState {
            score_left: self.score_left,
            score_right: self.score_right,
            remaining_secs: self.remaining_secs,
            phase: self.phase,
            left_name: self.left.name.clone(),
            right_name: self.right.name.clone(),
        })
    }

    fn render_snapshot(&self) -> GameRenderSnapshot {
        let goal_flash_progress = if self.phase == MatchPhase::GoalPause && GOAL_PAUSE_SECS > 0.0 {
            (1.0 - self.goal_pause_secs / GOAL_PAUSE_SECS).clamp(0.0, 1.0)
        } else {
            0.0
        };
        GameRenderSnapshot::AirHockey(AirHockeyRenderState {
            puck_x: self.puck_pos.x,
            puck_y: self.puck_pos.y,
            puck_vx: self.puck_vel.x,
            puck_vy: self.puck_vel.y,
            left_x: self.left.pos.x,
            left_y: self.left.pos.y,
            left_vx: self.left.vel.x,
            left_vy: self.left.vel.y,
            left_speed: self.left.vel.len(),
            right_x: self.right.pos.x,
            right_y: self.right.pos.y,
            right_vx: self.right.vel.x,
            right_vy: self.right.vel.y,
            right_speed: self.right.vel.len(),
            obstacles: self
                .obstacles
                .iter()
                .map(MovingObstacle::snapshot)
                .collect(),
            puck_trail: self.puck_trail.iter().copied().collect(),
            impacts: self.impacts.clone(),
            shake_intensity: self.shake_intensity,
            goal_flash_side: self.goal_flash_side,
            goal_flash_progress,
            last_hit_side: self.last_hit_side,
            match_elapsed_secs: self.match_elapsed_secs,
            score_left: self.score_left,
            score_right: self.score_right,
            remaining_secs: self.remaining_secs,
            phase: self.phase,
            left_name: self.left.name.clone(),
            right_name: self.right.name.clone(),
        })
    }

    fn is_finished(&self) -> Option<MatchOutcome> {
        if self.phase == MatchPhase::Finished {
            Some(self.build_outcome())
        } else {
            None
        }
    }
}

/// Linearly interpolates two consecutive Air Hockey simulation snapshots for
/// smooth 60 Hz TV rendering.
pub fn interpolate_air_hockey(
    prev: &AirHockeyRenderState,
    curr: &AirHockeyRenderState,
    alpha: f32,
) -> AirHockeyRenderState {
    let t = alpha.clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * t;

    let obstacles = curr
        .obstacles
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if let Some(p) = prev.obstacles.get(i) {
                if p.shape == c.shape {
                    // Shortest-path angle lerp
                    let mut da = (c.angle - p.angle) % TAU;
                    if da > std::f32::consts::PI {
                        da -= TAU;
                    } else if da < -std::f32::consts::PI {
                        da += TAU;
                    }
                    return ObstacleSnapshot {
                        x: lerp(p.x, c.x),
                        y: lerp(p.y, c.y),
                        radius: c.radius,
                        angle: p.angle + da * t,
                        shape: c.shape,
                        hit_flash: lerp(p.hit_flash, c.hit_flash),
                    };
                }
            }
            *c
        })
        .collect();

    // Avoid interpolating across a goal puck reset jump.
    let puck_jump = (curr.puck_x - prev.puck_x).hypot(curr.puck_y - prev.puck_y);
    let (puck_x, puck_y) = if puck_jump > 0.4 {
        (curr.puck_x, curr.puck_y)
    } else {
        (
            lerp(prev.puck_x, curr.puck_x),
            lerp(prev.puck_y, curr.puck_y),
        )
    };

    AirHockeyRenderState {
        puck_x,
        puck_y,
        puck_vx: curr.puck_vx,
        puck_vy: curr.puck_vy,
        left_x: lerp(prev.left_x, curr.left_x),
        left_y: lerp(prev.left_y, curr.left_y),
        left_vx: lerp(prev.left_vx, curr.left_vx),
        left_vy: lerp(prev.left_vy, curr.left_vy),
        left_speed: lerp(prev.left_speed, curr.left_speed),
        right_x: lerp(prev.right_x, curr.right_x),
        right_y: lerp(prev.right_y, curr.right_y),
        right_vx: lerp(prev.right_vx, curr.right_vx),
        right_vy: lerp(prev.right_vy, curr.right_vy),
        right_speed: lerp(prev.right_speed, curr.right_speed),
        obstacles,
        puck_trail: curr.puck_trail.clone(),
        impacts: curr.impacts.clone(),
        shake_intensity: lerp(prev.shake_intensity, curr.shake_intensity),
        goal_flash_side: curr.goal_flash_side,
        goal_flash_progress: lerp(prev.goal_flash_progress, curr.goal_flash_progress),
        last_hit_side: curr.last_hit_side,
        match_elapsed_secs: lerp(prev.match_elapsed_secs, curr.match_elapsed_secs),
        score_left: curr.score_left,
        score_right: curr.score_right,
        remaining_secs: curr.remaining_secs,
        phase: curr.phase,
        left_name: curr.left_name.clone(),
        right_name: curr.right_name.clone(),
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn cap_speed(v: &mut Vec2, max_speed: f32) {
    let l = v.len();
    if l > max_speed {
        *v = v.scale(max_speed / l);
    }
}

fn emit_impact(audio: &mut Vec<AudioCommand>, cmd: AudioCommand) {
    // Avoid emitting duplicate impact spam within the same substep tick.
    if audio.len() < 8 {
        audio.push(cmd);
    }
}

/// Solves smallest `t in [0, dt]` where `|dp + rv * t| == r`.
fn swept_circle_toi(dp: Vec2, rv: Vec2, r: f32, dt: f32) -> Option<f32> {
    let c = dp.len_sq() - r * r;
    if c <= 0.0 {
        return Some(0.0);
    }
    let a = rv.len_sq();
    if a < 1e-8 {
        return None;
    }
    let b = dp.dot(rv);
    if b >= 0.0 {
        // Moving apart
        return None;
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    if (0.0..=dt).contains(&t) {
        Some(t)
    } else {
        None
    }
}

fn collide_circle_circle(p: Vec2, r1: f32, c: Vec2, r2: f32) -> Option<(Vec2, f32)> {
    let d = p.sub(c);
    let min_dist = r1 + r2;
    let dist_sq = d.len_sq();
    if dist_sq < min_dist * min_dist {
        let dist = dist_sq.sqrt();
        let normal = if dist > 1e-6 {
            d.scale(1.0 / dist)
        } else {
            Vec2::new(1.0, 0.0)
        };
        Some((normal, min_dist - dist))
    } else {
        None
    }
}

/// Circle vs Oriented Bounding Box (square with half-extent `half`).
fn collide_circle_obb(p: Vec2, r: f32, center: Vec2, half: f32, angle: f32) -> Option<(Vec2, f32)> {
    let local = p.sub(center).rotate(-angle);
    let closest = Vec2::new(local.x.clamp(-half, half), local.y.clamp(-half, half));
    let diff = local.sub(closest);
    let dist_sq = diff.len_sq();

    if dist_sq >= r * r {
        return None;
    }

    let (local_normal, pen) = if dist_sq > 1e-10 {
        let dist = dist_sq.sqrt();
        (diff.scale(1.0 / dist), r - dist)
    } else {
        // Center is inside square — push out along closest face.
        let dx = half - local.x.abs();
        let dy = half - local.y.abs();
        if dx < dy {
            (
                Vec2::new(if local.x >= 0.0 { 1.0 } else { -1.0 }, 0.0),
                r + dx,
            )
        } else {
            (
                Vec2::new(0.0, if local.y >= 0.0 { 1.0 } else { -1.0 }),
                r + dy,
            )
        }
    };

    Some((local_normal.rotate(angle).normalized(), pen))
}

/// Circle vs Oriented Equilateral Triangle circumscribed by `radius`.
fn collide_circle_triangle(
    p: Vec2,
    r: f32,
    center: Vec2,
    radius: f32,
    angle: f32,
) -> Option<(Vec2, f32)> {
    let local = p.sub(center).rotate(-angle);
    let verts = [
        Vec2::new(radius, 0.0),
        Vec2::new(-0.5 * radius, 0.866_025_4 * radius),
        Vec2::new(-0.5 * radius, -0.866_025_4 * radius),
    ];

    let mut best_dist_sq = f32::MAX;
    let mut best_closest = Vec2::ZERO;
    for i in 0..3 {
        let a = verts[i];
        let b = verts[(i + 1) % 3];
        let c = closest_point_on_segment(local, a, b);
        let d2 = local.sub(c).len_sq();
        if d2 < best_dist_sq {
            best_dist_sq = d2;
            best_closest = c;
        }
    }

    let inside = point_in_triangle(local, verts[0], verts[1], verts[2]);
    if !inside && best_dist_sq >= r * r {
        return None;
    }

    let dist = best_dist_sq.sqrt();
    let (local_normal, pen) = if inside {
        let n = best_closest.sub(local).normalized();
        (n, r + dist)
    } else if dist > 1e-6 {
        (local.sub(best_closest).scale(1.0 / dist), r - dist)
    } else {
        (local.normalized(), r)
    };

    Some((local_normal.rotate(angle).normalized(), pen))
}

fn closest_point_on_segment(p: Vec2, a: Vec2, b: Vec2) -> Vec2 {
    let ab = b.sub(a);
    let ab_len_sq = ab.len_sq();
    if ab_len_sq < 1e-8 {
        return a;
    }
    let t = (p.sub(a).dot(ab) / ab_len_sq).clamp(0.0, 1.0);
    a.add(ab.scale(t))
}

fn point_in_triangle(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    let cross = |u: Vec2, v: Vec2, w: Vec2| (v.x - u.x) * (w.y - u.y) - (v.y - u.y) * (w.x - u.x);
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_players() -> Vec<PlayerSlot> {
        vec![
            PlayerSlot {
                id: PlayerId(1),
                name: "Alice".into(),
                seat: 0,
                car_color: protocol::CarColor::Cyan,
            },
            PlayerSlot {
                id: PlayerId(2),
                name: "Bob".into(),
                seat: 1,
                car_color: protocol::CarColor::Red,
            },
        ]
    }

    fn opts(duration_secs: i32, obstacle_count: i32) -> BTreeMap<String, GameOptionValue> {
        let mut map = BTreeMap::new();
        map.insert(
            OPT_MATCH_DURATION.into(),
            GameOptionValue::Int(duration_secs),
        );
        map.insert(
            OPT_OBSTACLE_COUNT.into(),
            GameOptionValue::Int(obstacle_count),
        );
        map
    }

    #[test]
    fn match_timer_counts_down_and_finishes() {
        let mut game = AirHockeyGame::with_seed(42);
        game.start(&two_players(), &opts(30, 0)).unwrap();

        let dt = 1.0 / 120.0;
        let mut finished = None;
        for _ in 0..(30 * 120 + 5) {
            let out = game.tick(dt);
            if out.finished.is_some() {
                finished = out.finished;
                break;
            }
        }
        let outcome = finished.expect("match should finish when timer hits 0");
        assert!(outcome.winner_name.is_none(), "0-0 should be a draw");
        assert_eq!(game.phase, MatchPhase::Finished);
        assert!(game.remaining_secs <= 0.0);
    }

    #[test]
    fn mallets_are_strictly_clamped_to_own_half_and_rails() {
        let mut game = AirHockeyGame::with_seed(7);
        game.start(&two_players(), &opts(120, 0)).unwrap();

        // Try pushing left mallet far into right half and out of top/bottom rails.
        game.left.set_target_world(0.95, 5.0);
        game.right.set_target_world(-0.95, -5.0);

        for _ in 0..240 {
            game.tick(1.0 / 120.0);
            assert!(
                game.left.pos.x <= -MALLET_RADIUS + 1e-5,
                "left mallet crossed centerline: {}",
                game.left.pos.x
            );
            assert!(
                game.left.pos.x >= -RINK_HALF_W + MALLET_RADIUS - 1e-5,
                "left mallet left rink: {}",
                game.left.pos.x
            );
            assert!(
                game.left.pos.y.abs() <= RINK_HALF_H - MALLET_RADIUS + 1e-5,
                "left mallet crossed rail: {}",
                game.left.pos.y
            );

            assert!(
                game.right.pos.x >= MALLET_RADIUS - 1e-5,
                "right mallet crossed centerline: {}",
                game.right.pos.x
            );
            assert!(
                game.right.pos.x <= RINK_HALF_W - MALLET_RADIUS + 1e-5,
                "right mallet left rink: {}",
                game.right.pos.x
            );
            assert!(
                game.right.pos.y.abs() <= RINK_HALF_H - MALLET_RADIUS + 1e-5,
                "right mallet crossed rail: {}",
                game.right.pos.y
            );
        }
    }

    #[test]
    fn obstacle_spawning_zero_and_all_shapes() {
        let mut game = AirHockeyGame::with_seed(99);
        game.start(&two_players(), &opts(120, 0)).unwrap();
        assert_eq!(game.obstacles.len(), 0);

        game.start(&two_players(), &opts(120, 6)).unwrap();
        assert_eq!(game.obstacles.len(), 6);

        let has_tri = game
            .obstacles
            .iter()
            .any(|o| o.shape == ObstacleShape::Triangle);
        let has_cir = game
            .obstacles
            .iter()
            .any(|o| o.shape == ObstacleShape::Circle);
        let has_sq = game
            .obstacles
            .iter()
            .any(|o| o.shape == ObstacleShape::Square);
        assert!(
            has_tri && has_cir && has_sq,
            "should spawn triangle, circle, and square"
        );

        let initial_positions: Vec<(f32, f32)> =
            game.obstacles.iter().map(|o| (o.pos.x, o.pos.y)).collect();
        for _ in 0..30 {
            game.tick(1.0 / 120.0);
        }
        let moved = game
            .obstacles
            .iter()
            .zip(initial_positions.iter())
            .any(|(o, (ix, iy))| (o.pos.x - ix).abs() > 1e-3 || (o.pos.y - iy).abs() > 1e-3);
        assert!(moved, "obstacles should drift across the field");
    }

    #[test]
    fn puck_deflects_off_circle_square_and_triangle_obstacles() {
        for shape in [
            ObstacleShape::Circle,
            ObstacleShape::Square,
            ObstacleShape::Triangle,
        ] {
            let mut game = AirHockeyGame::with_seed(11);
            game.start(&two_players(), &opts(120, 0)).unwrap();
            game.obstacles.push(MovingObstacle {
                pos: Vec2::new(0.2, 0.0),
                vel: Vec2::ZERO,
                radius: OBSTACLE_RADIUS,
                angle: 0.35,
                angular_vel: 0.0,
                shape,
                hit_flash: 0.0,
            });
            game.puck_pos = Vec2::new(-0.1, 0.0);
            game.puck_vel = Vec2::new(1.8, 0.0);

            let mut saw_obstacle_audio = false;
            for _ in 0..60 {
                let out = game.tick(1.0 / 120.0);
                if out
                    .audio_commands
                    .iter()
                    .any(|c| matches!(c, AudioCommand::PuckObstacleImpact { .. }))
                {
                    saw_obstacle_audio = true;
                    break;
                }
            }

            assert!(
                saw_obstacle_audio,
                "expected PuckObstacleImpact audio event for shape {:?}",
                shape
            );
            assert!(
                game.puck_vel.x < 0.5,
                "puck should deflect off {:?}, got vx={}",
                shape,
                game.puck_vel.x
            );
        }
    }

    #[test]
    fn substepped_swept_collision_prevents_tunneling() {
        let mut game = AirHockeyGame::with_seed(123);
        game.start(&two_players(), &opts(120, 0)).unwrap();

        // Keep left mallet out of the horizontal lane so we isolate the right-mallet rebound.
        game.left.pos = Vec2::new(-0.65, 0.35);
        game.left.target = game.left.pos;

        // Right mallet charges left toward an incoming MAX_PUCK_SPEED puck (worst-case closing speed).
        game.right.pos = Vec2::new(0.45, 0.0);
        game.right.set_target_world(0.10, 0.0);
        game.puck_pos = Vec2::new(0.12, 0.0);
        game.puck_vel = Vec2::new(MAX_PUCK_SPEED, 0.0);

        let mut hit_mallet = false;
        for _ in 0..20 {
            let out = game.tick(1.0 / 120.0);
            if out
                .audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::PuckMalletImpact { .. }))
            {
                hit_mallet = true;
            }
            // Puck must NEVER tunnel past the right mallet onto x > right.pos.x
            assert!(
                game.puck_pos.x < game.right.pos.x,
                "puck tunneled past mallet: puck_x={}, mallet_x={}",
                game.puck_pos.x,
                game.right.pos.x
            );
        }
        assert!(hit_mallet, "expected swept puck-mallet collision");
        assert!(game.puck_vel.x < 0.0, "puck should rebound leftward");
    }

    #[test]
    fn goal_scoring_increments_score_and_enters_goal_pause() {
        let mut game = AirHockeyGame::with_seed(5);
        game.start(&two_players(), &opts(120, 0)).unwrap();
        // Move right mallet out of the way and shoot into right goal mouth.
        game.right.pos = Vec2::new(0.5, 0.4);
        game.right.target = game.right.pos;
        game.puck_pos = Vec2::new(0.85, 0.0);
        game.puck_vel = Vec2::new(2.5, 0.0);

        let mut scored = false;
        for _ in 0..30 {
            let out = game.tick(1.0 / 120.0);
            if out
                .audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::GoalScored { side: Side::Left }))
            {
                scored = true;
                break;
            }
        }
        assert!(scored, "expected left player goal");
        assert_eq!(game.score_left, 1);
        assert_eq!(game.score_right, 0);
        assert_eq!(game.phase, MatchPhase::GoalPause);
    }

    #[test]
    fn gentle_push_accelerates_stationary_puck_at_pusher_speed() {
        let mut game = AirHockeyGame::with_seed(17);
        game.start(&two_players(), &opts(120, 0)).unwrap();

        // Stationary puck on left half; left mallet approaches gently at 0.40 units/s
        // with realistic 60 Hz phone touch updates (every 2 server ticks at 120 Hz).
        game.right.pos = Vec2::new(0.65, 0.35);
        game.right.target = game.right.pos;
        game.puck_pos = Vec2::new(-0.30, 0.0);
        game.puck_vel = Vec2::ZERO;

        let push_speed = 0.40_f32;
        let mut finger_x = -0.48_f32;
        game.left.pos = Vec2::new(finger_x, 0.0);
        game.left.target = game.left.pos;

        let dt = 1.0 / 120.0;
        let mut peak_puck_vx = 0.0_f32;
        for tick in 0..50 {
            if tick % 2 == 0 {
                finger_x += push_speed * (2.0 * dt);
                game.left.set_target_world(finger_x, 0.0);
            }
            game.tick(dt);
            peak_puck_vx = peak_puck_vx.max(game.puck_vel.x);
        }

        assert!(
            peak_puck_vx >= push_speed * 0.85 && peak_puck_vx <= push_speed * 1.20,
            "gentle push at {:.2} units/s should accelerate stationary puck to ~pusher speed, got {:.3}",
            push_speed,
            peak_puck_vx
        );
    }

    #[test]
    fn hard_strike_launches_puck_faster_than_gentle_push() {
        let mut game = AirHockeyGame::with_seed(19);
        game.start(&two_players(), &opts(120, 0)).unwrap();

        game.right.pos = Vec2::new(0.65, 0.35);
        game.right.target = game.right.pos;
        game.puck_pos = Vec2::new(-0.25, 0.0);
        game.puck_vel = Vec2::ZERO;

        game.left.pos = Vec2::new(-0.60, 0.0);
        game.left.set_target_world(-MALLET_RADIUS, 0.0);

        for _ in 0..25 {
            game.tick(1.0 / 120.0);
        }
        assert!(
            game.puck_vel.x > 2.2,
            "fast strike should launch puck crisply, got vx={:.3}",
            game.puck_vel.x
        );
    }

    #[test]
    fn stationary_mallet_rebounds_fast_puck_cleanly() {
        let mut game = AirHockeyGame::with_seed(23);
        game.start(&two_players(), &opts(120, 0)).unwrap();

        game.left.pos = Vec2::new(-0.65, 0.35);
        game.left.target = game.left.pos;
        game.right.pos = Vec2::new(0.45, 0.0);
        game.right.target = game.right.pos;
        game.puck_pos = Vec2::new(0.15, 0.0);
        game.puck_vel = Vec2::new(2.0, 0.0);

        for _ in 0..20 {
            game.tick(1.0 / 120.0);
        }
        assert!(
            game.puck_vel.x < -1.4,
            "fast puck should rebound crisply off stationary mallet, got vx={:.3}",
            game.puck_vel.x
        );
    }

    #[test]
    fn vfx_trail_impacts_goal_post_and_final_countdown_audio_trigger() {
        let mut game = AirHockeyGame::with_seed(31);
        game.start(&two_players(), &opts(30, 0)).unwrap();

        // First tick should emit PuckDrop
        let first = game.tick(1.0 / 120.0);
        assert!(
            first
                .audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::PuckDrop)),
            "expected PuckDrop on match start"
        );

        // Aim puck straight at right top goal post (+1.0, +GOAL_HALF_H)
        game.right.pos = Vec2::new(0.5, -0.35);
        game.right.target = game.right.pos;
        game.puck_pos = Vec2::new(0.70, GOAL_HALF_H);
        game.puck_vel = Vec2::new(2.4, 0.0);

        let mut saw_post_audio = false;
        let mut saw_post_impact = false;
        for _ in 0..40 {
            let out = game.tick(1.0 / 120.0);
            if out
                .audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::PuckPostImpact { .. }))
            {
                saw_post_audio = true;
            }
            if game
                .impacts
                .iter()
                .any(|i| i.kind == AirHockeyImpactKind::GoalPost)
            {
                saw_post_impact = true;
            }
        }
        assert!(saw_post_audio, "expected PuckPostImpact audio");
        assert!(saw_post_impact, "expected GoalPost visual impact");
        assert!(
            !game.puck_trail.is_empty(),
            "fast moving puck should populate trail"
        );

        // Advance timer into final 3 seconds -> urgent CountdownTick & buzzer at 0
        game.remaining_secs = 2.05;
        let mut saw_urgent_tick = false;
        let mut saw_buzzer = false;
        for _ in 0..300 {
            let out = game.tick(1.0 / 120.0);
            if out
                .audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::CountdownTick { urgent: true }))
            {
                saw_urgent_tick = true;
            }
            if out
                .audio_commands
                .iter()
                .any(|c| matches!(c, AudioCommand::AirHockeyBuzzer))
            {
                saw_buzzer = true;
                break;
            }
        }
        assert!(
            saw_urgent_tick,
            "expected urgent countdown tick in final 3s"
        );
        assert!(saw_buzzer, "expected AirHockeyBuzzer on match completion");
    }
}
