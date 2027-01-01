use serde::{Deserialize, Serialize};

/// Number of built-in non-scrolling single-screen racing circuits.
pub const TRACK_COUNT: usize = 9;

/// Logical playfield bounds for Top-Down Racer (2:1 aspect, matching the
/// 1280x648 TV viewport below the 72px HUD bar).
pub const TRACK_WORLD_HALF_W: f32 = 1.0;
pub const TRACK_WORLD_HALF_H: f32 = 0.50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackDifficulty {
    Easy,
    Medium,
    Hard,
}

impl TrackDifficulty {
    pub fn label(self) -> &'static str {
        match self {
            TrackDifficulty::Easy => "Easy",
            TrackDifficulty::Medium => "Medium",
            TrackDifficulty::Hard => "Hard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrackPoint {
    pub x: f32,
    pub y: f32,
}

impl TrackPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackDefinition {
    pub id: u8,
    pub name: String,
    pub difficulty: TrackDifficulty,
    pub road_half_width: f32,
    pub curb_width: f32,
    /// Index into `points` where the Start/Finish line sits.
    pub start_index: usize,
    /// Uniformly arc-length resampled closed loop centerline points.
    pub points: Vec<TrackPoint>,
    /// Total perimeter length in logical world units.
    pub total_length: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct TrackClosest {
    /// Distance from query point to nearest centerline segment.
    pub distance: f32,
    /// Normalized progress along the loop in `[0.0, 1.0)`, where `0.0` is the
    /// start/finish line and progress increases in the race direction.
    pub progress: f32,
    /// Forward unit tangent angle (radians) at the closest point.
    pub tangent_angle: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct GridPose {
    pub x: f32,
    pub y: f32,
    pub heading: f32,
}

struct TrackSpec {
    id: u8,
    name: &'static str,
    difficulty: TrackDifficulty,
    road_half_width: f32,
    curb_width: f32,
    /// Target start/finish location along the loop; the nearest resampled point
    /// becomes `start_index`.
    start_hint: (f32, f32),
    control_points: &'static [(f32, f32)],
}

const TRACK_SPECS: [TrackSpec; TRACK_COUNT] = [
    // 0: Sunset Oval — fast wide speedway
    TrackSpec {
        id: 0,
        name: "Sunset Oval",
        difficulty: TrackDifficulty::Easy,
        road_half_width: 0.080,
        curb_width: 0.012,
        start_hint: (0.0, 0.35),
        control_points: &[
            (-0.52, -0.35),
            (0.0, -0.35),
            (0.52, -0.35),
            (0.79, -0.20),
            (0.83, 0.0),
            (0.79, 0.20),
            (0.52, 0.35),
            (0.0, 0.35),
            (-0.52, 0.35),
            (-0.79, 0.20),
            (-0.83, 0.0),
            (-0.79, -0.20),
        ],
    },
    // 1: Sketch GP — modeled directly on the user's hand-drawn layout
    // Left start straight going down -> bottom archway -> right lobe -> upper S-curve
    TrackSpec {
        id: 1,
        name: "Sketch GP",
        difficulty: TrackDifficulty::Medium,
        road_half_width: 0.060,
        curb_width: 0.010,
        start_hint: (-0.80, -0.02),
        control_points: &[
            (-0.80, -0.18),
            (-0.80, 0.06),
            (-0.80, 0.28),
            (-0.68, 0.38),
            (-0.52, 0.34),
            (-0.46, 0.14),
            (-0.28, 0.02),
            (-0.02, 0.02),
            (0.16, 0.16),
            (0.24, 0.34),
            (0.46, 0.38),
            (0.74, 0.34),
            (0.82, 0.18),
            (0.74, 0.02),
            (0.48, -0.04),
            (0.44, -0.22),
            (0.46, -0.36),
            (0.24, -0.38),
            (0.06, -0.26),
            (-0.22, -0.25),
            (-0.48, -0.36),
            (-0.72, -0.34),
        ],
    },
    // 2: Twin Hairpins — classic peanut circuit with two hard braking zones
    TrackSpec {
        id: 2,
        name: "Twin Hairpins",
        difficulty: TrackDifficulty::Easy,
        road_half_width: 0.072,
        curb_width: 0.011,
        start_hint: (0.0, -0.22),
        control_points: &[
            (-0.56, -0.35),
            (-0.24, -0.30),
            (0.0, -0.22),
            (0.24, -0.30),
            (0.56, -0.35),
            (0.81, -0.20),
            (0.83, 0.0),
            (0.81, 0.20),
            (0.56, 0.35),
            (0.24, 0.30),
            (0.0, 0.22),
            (-0.24, 0.30),
            (-0.56, 0.35),
            (-0.81, 0.20),
            (-0.83, 0.0),
            (-0.81, -0.20),
        ],
    },
    // 3: Clover Chicane — symmetric 4-lobe technical circuit
    TrackSpec {
        id: 3,
        name: "Clover Chicane",
        difficulty: TrackDifficulty::Medium,
        road_half_width: 0.066,
        curb_width: 0.010,
        start_hint: (-0.42, -0.35),
        control_points: &[
            (-0.58, -0.35),
            (-0.26, -0.34),
            (0.0, -0.17),
            (0.26, -0.34),
            (0.58, -0.35),
            (0.82, -0.18),
            (0.68, 0.0),
            (0.82, 0.18),
            (0.58, 0.35),
            (0.26, 0.34),
            (0.0, 0.17),
            (-0.26, 0.34),
            (-0.58, 0.35),
            (-0.82, 0.18),
            (-0.68, 0.0),
            (-0.82, -0.18),
        ],
    },
    // 4: Harbor Docks — street circuit with crisp 90-degree corners & long straights
    TrackSpec {
        id: 4,
        name: "Harbor Docks",
        difficulty: TrackDifficulty::Medium,
        road_half_width: 0.068,
        curb_width: 0.011,
        start_hint: (-0.12, -0.36),
        control_points: &[
            (-0.72, -0.36),
            (-0.20, -0.36),
            (0.32, -0.36),
            (0.74, -0.36),
            (0.83, -0.24),
            (0.83, -0.06),
            (0.70, 0.04),
            (0.34, 0.04),
            (0.24, 0.14),
            (0.30, 0.30),
            (0.18, 0.37),
            (-0.26, 0.37),
            (-0.70, 0.37),
            (-0.82, 0.25),
            (-0.82, 0.0),
            (-0.82, -0.24),
        ],
    },
    // 5: Alpine Switchback — full-screen mountain hairpins
    TrackSpec {
        id: 5,
        name: "Alpine Switchback",
        difficulty: TrackDifficulty::Hard,
        road_half_width: 0.056,
        curb_width: 0.009,
        start_hint: (0.0, -0.37),
        control_points: &[
            (-0.68, -0.37),
            (-0.10, -0.37),
            (0.56, -0.37),
            (0.82, -0.29),
            (0.80, -0.16),
            (0.56, -0.12),
            (0.08, -0.12),
            (-0.34, -0.12),
            (-0.48, 0.01),
            (-0.34, 0.13),
            (0.12, 0.13),
            (0.62, 0.13),
            (0.82, 0.23),
            (0.76, 0.36),
            (0.42, 0.38),
            (-0.24, 0.38),
            (-0.72, 0.37),
            (-0.84, 0.24),
            (-0.84, 0.0),
            (-0.84, -0.24),
        ],
    },
    // 6: Kidney Sprint — sweeping outer speed bowl + tight right infield hook
    TrackSpec {
        id: 6,
        name: "Kidney Sprint",
        difficulty: TrackDifficulty::Easy,
        road_half_width: 0.070,
        curb_width: 0.011,
        start_hint: (-0.25, 0.36),
        control_points: &[
            (-0.78, -0.22),
            (-0.46, -0.36),
            (0.05, -0.37),
            (0.56, -0.36),
            (0.82, -0.24),
            (0.74, -0.06),
            (0.36, -0.08),
            (0.14, 0.04),
            (0.34, 0.16),
            (0.76, 0.18),
            (0.80, 0.32),
            (0.52, 0.37),
            (0.05, 0.37),
            (-0.50, 0.36),
            (-0.80, 0.22),
            (-0.83, 0.0),
        ],
    },
    // 7: Serpentine — continuous rhythmic left-right ribbon curves
    TrackSpec {
        id: 7,
        name: "Serpentine",
        difficulty: TrackDifficulty::Hard,
        road_half_width: 0.060,
        curb_width: 0.010,
        start_hint: (-0.82, 0.0),
        control_points: &[
            (-0.82, -0.14),
            (-0.62, -0.36),
            (-0.38, -0.34),
            (-0.18, -0.16),
            (0.04, -0.36),
            (0.28, -0.16),
            (0.54, -0.36),
            (0.80, -0.24),
            (0.84, 0.0),
            (0.78, 0.26),
            (0.52, 0.36),
            (0.26, 0.16),
            (0.02, 0.36),
            (-0.22, 0.16),
            (-0.48, 0.36),
            (-0.76, 0.26),
            (-0.83, 0.06),
        ],
    },
    // 8: Grand Prix — full championship circuit with long straight & technical esses
    TrackSpec {
        id: 8,
        name: "Grand Prix",
        difficulty: TrackDifficulty::Hard,
        road_half_width: 0.060,
        curb_width: 0.010,
        start_hint: (0.0, 0.37),
        control_points: &[
            (-0.58, 0.37),
            (0.0, 0.37),
            (0.56, 0.37),
            (0.82, 0.26),
            (0.83, 0.04),
            (0.66, -0.07),
            (0.46, -0.14),
            (0.54, -0.34),
            (0.32, -0.38),
            (0.12, -0.24),
            (-0.08, -0.14),
            (-0.26, -0.34),
            (-0.58, -0.36),
            (-0.82, -0.24),
            (-0.83, -0.04),
            (-0.62, 0.06),
            (-0.78, 0.24),
        ],
    },
];

pub fn track_names() -> Vec<String> {
    TRACK_SPECS.iter().map(|s| s.name.to_string()).collect()
}

pub fn all_tracks() -> Vec<TrackDefinition> {
    (0..TRACK_COUNT).map(|i| build_track(i as u8)).collect()
}

pub fn build_track(track_id: u8) -> TrackDefinition {
    let idx = (track_id as usize).min(TRACK_COUNT - 1);
    let spec = &TRACK_SPECS[idx];

    // Dense Catmull-Rom sampling followed by uniform arc-length resampling.
    let dense = sample_closed_catmull_rom(spec.control_points, 24);
    let (points, total_length) = resample_closed_uniform(&dense, 220);

    // Pick start_index nearest to spec.start_hint
    let mut start_index = 0usize;
    let mut best_d2 = f32::MAX;
    for (i, p) in points.iter().enumerate() {
        let dx = p.x - spec.start_hint.0;
        let dy = p.y - spec.start_hint.1;
        let d2 = dx * dx + dy * dy;
        if d2 < best_d2 {
            best_d2 = d2;
            start_index = i;
        }
    }

    TrackDefinition {
        id: spec.id,
        name: spec.name.to_string(),
        difficulty: spec.difficulty,
        road_half_width: spec.road_half_width,
        curb_width: spec.curb_width,
        start_index,
        points,
        total_length,
    }
}

/// Evaluates closest point on the closed track centerline polyline, returning
/// distance from centerline, normalized progress `[0.0, 1.0)` relative to
/// `start_index`, and forward tangent angle in radians.
pub fn closest_track_sample(track: &TrackDefinition, x: f32, y: f32) -> TrackClosest {
    let n = track.points.len();
    debug_assert!(n >= 3);

    let mut best_dist_sq = f32::MAX;
    let mut best_seg = 0usize;
    let mut best_t = 0.0_f32;
    let mut best_dx = 1.0_f32;
    let mut best_dy = 0.0_f32;

    for i in 0..n {
        let a = track.points[i];
        let b = track.points[(i + 1) % n];
        let abx = b.x - a.x;
        let aby = b.y - a.y;
        let len_sq = abx * abx + aby * aby;
        let t = if len_sq > 1e-10 {
            (((x - a.x) * abx + (y - a.y) * aby) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let px = a.x + abx * t;
        let py = a.y + aby * t;
        let dx = x - px;
        let dy = y - py;
        let d2 = dx * dx + dy * dy;
        if d2 < best_dist_sq {
            best_dist_sq = d2;
            best_seg = i;
            best_t = t;
            best_dx = abx;
            best_dy = aby;
        }
    }

    // Because `points` is uniformly arc-length resampled, `(seg + t) / n` is
    // accurate normalized arc-length progress.
    let raw_idx = (best_seg as f32 + best_t) - track.start_index as f32;
    let progress = raw_idx.rem_euclid(n as f32) / n as f32;

    TrackClosest {
        distance: best_dist_sq.sqrt(),
        progress,
        tangent_angle: best_dy.atan2(best_dx),
    }
}

/// Returns the forward unit tangent `(tx, ty)` and right-hand normal `(nx, ny)`
/// at a point index along the loop.
pub fn point_frame(track: &TrackDefinition, idx: usize) -> (f32, f32, f32, f32) {
    let n = track.points.len();
    let prev = track.points[(idx + n - 1) % n];
    let next = track.points[(idx + 1) % n];
    let dx = next.x - prev.x;
    let dy = next.y - prev.y;
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let tx = dx / len;
    let ty = dy / len;
    // Right-hand normal
    let nx = -ty;
    let ny = tx;
    (tx, ty, nx, ny)
}

/// Computes a staggered 2x2 starting grid pose behind the start/finish line.
/// In 1-player Time Trial (`slot_index == 0`, `total_players == 1`), places the
/// car dead-center just behind the start line.
pub fn grid_pose(track: &TrackDefinition, slot_index: usize, total_players: usize) -> GridPose {
    let n = track.points.len();
    let seg_len = track.total_length / n as f32;

    let (back_dist, lat_offset) = if total_players <= 1 {
        (0.055_f32, 0.0_f32)
    } else {
        let row = slot_index / 2; // 0 = front row, 1 = back row
        let col = slot_index % 2; // 0 = left lane, 1 = right lane
        let lateral_mag = track.road_half_width * 0.42;
        let lat = if col == 0 { -lateral_mag } else { lateral_mag };
        let back = 0.052 + (row as f32) * 0.068 + (col as f32) * 0.016;
        (back, lat)
    };

    let back_steps = (back_dist / seg_len).round() as usize;
    let idx = (track.start_index + n - (back_steps % n)) % n;
    let p = track.points[idx];
    let (tx, ty, nx, ny) = point_frame(track, idx);

    GridPose {
        x: p.x + nx * lat_offset,
        y: p.y + ny * lat_offset,
        heading: ty.atan2(tx),
    }
}

fn sample_closed_catmull_rom(ctrl: &[(f32, f32)], steps_per_seg: usize) -> Vec<TrackPoint> {
    let n = ctrl.len();
    let mut out = Vec::with_capacity(n * steps_per_seg);

    for i in 0..n {
        let p0 = ctrl[(i + n - 1) % n];
        let p1 = ctrl[i];
        let p2 = ctrl[(i + 1) % n];
        let p3 = ctrl[(i + 2) % n];

        for s in 0..steps_per_seg {
            let t = s as f32 / steps_per_seg as f32;
            let (x, y) = catmull_rom_centripetal(p0, p1, p2, p3, t);
            out.push(TrackPoint::new(x, y));
        }
    }
    out
}

fn catmull_rom_centripetal(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    u: f32,
) -> (f32, f32) {
    let dist_alpha = |a: (f32, f32), b: (f32, f32)| -> f32 {
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        (dx * dx + dy * dy).sqrt().powf(0.5).max(1e-4)
    };

    let t0 = 0.0_f32;
    let t1 = t0 + dist_alpha(p0, p1);
    let t2 = t1 + dist_alpha(p1, p2);
    let t3 = t2 + dist_alpha(p2, p3);

    let t = t1 + (t2 - t1) * u;

    let lerp_pt = |a: (f32, f32), b: (f32, f32), ta: f32, tb: f32| -> (f32, f32) {
        let denom = (tb - ta).max(1e-5);
        let w1 = (tb - t) / denom;
        let w2 = (t - ta) / denom;
        (a.0 * w1 + b.0 * w2, a.1 * w1 + b.1 * w2)
    };

    let a1 = lerp_pt(p0, p1, t0, t1);
    let a2 = lerp_pt(p1, p2, t1, t2);
    let a3 = lerp_pt(p2, p3, t2, t3);

    let b1 = lerp_pt(a1, a2, t0, t2);
    let b2 = lerp_pt(a2, a3, t1, t3);

    lerp_pt(b1, b2, t1, t2)
}

fn resample_closed_uniform(dense: &[TrackPoint], target_count: usize) -> (Vec<TrackPoint>, f32) {
    let m = dense.len();
    let mut cum = Vec::with_capacity(m + 1);
    cum.push(0.0_f32);
    for i in 0..m {
        let a = dense[i];
        let b = dense[(i + 1) % m];
        let seg = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
        cum.push(cum[i] + seg);
    }
    let total = *cum.last().unwrap_or(&1.0);
    let mut out = Vec::with_capacity(target_count);
    let mut seg_idx = 0usize;

    for k in 0..target_count {
        let target_s = (k as f32 / target_count as f32) * total;
        while seg_idx + 1 < m && cum[seg_idx + 1] < target_s {
            seg_idx += 1;
        }
        let s0 = cum[seg_idx];
        let s1 = cum[seg_idx + 1];
        let frac = if (s1 - s0) > 1e-6 {
            ((target_s - s0) / (s1 - s0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let a = dense[seg_idx];
        let b = dense[(seg_idx + 1) % m];
        out.push(TrackPoint::new(
            a.x + (b.x - a.x) * frac,
            a.y + (b.y - a.y) * frac,
        ));
    }
    (out, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_nine_tracks_fit_viewport_do_not_overlap_and_have_valid_grids() {
        let tracks = all_tracks();
        assert_eq!(tracks.len(), TRACK_COUNT);

        for track in &tracks {
            let full_half = track.road_half_width + track.curb_width;
            assert!(
                track.total_length > 2.0,
                "track '{}' too short ({})",
                track.name,
                track.total_length
            );

            // 1. All road + curb points stay cleanly inside viewport bounds
            for p in &track.points {
                assert!(
                    p.x.abs() + full_half <= TRACK_WORLD_HALF_W - 0.01,
                    "track '{}' X out of bounds at ({:.3}, {:.3}) with half {:.3}",
                    track.name,
                    p.x,
                    p.y,
                    full_half
                );
                assert!(
                    p.y.abs() + full_half <= TRACK_WORLD_HALF_H - 0.005,
                    "track '{}' Y out of bounds at ({:.3}, {:.3}) with half {:.3}",
                    track.name,
                    p.x,
                    p.y,
                    full_half
                );
            }

            // 2. Non-adjacent centerline points must not overlap (no self-intersection)
            let n = track.points.len();
            let min_clear = full_half * 2.05;
            // Arc-length separation needed so adjacent curve points aren't flagged:
            // at least 2.6 * full_half along the loop.
            let seg_len = track.total_length / n as f32;
            let skip_steps = ((full_half * 4.2) / seg_len).ceil() as usize;

            for i in 0..n {
                for j in (i + 1)..n {
                    let ring_diff = (j - i).min(n - (j - i));
                    if ring_diff <= skip_steps {
                        continue;
                    }
                    let a = track.points[i];
                    let b = track.points[j];
                    let dist = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
                    assert!(
                        dist >= min_clear,
                        "track '{}' lanes too close ({:.3} < {:.3}) between idx {} ({:.2},{:.2}) and {} ({:.2},{:.2})",
                        track.name,
                        dist,
                        min_clear,
                        i,
                        a.x,
                        a.y,
                        j,
                        b.x,
                        b.y
                    );
                }
            }

            // 3. Starting grid poses (1..=4 players) sit cleanly on asphalt
            for total_players in [1usize, 4usize] {
                for slot in 0..total_players {
                    let pose = grid_pose(track, slot, total_players);
                    let closest = closest_track_sample(track, pose.x, pose.y);
                    assert!(
                        closest.distance < track.road_half_width * 0.85,
                        "track '{}' grid slot {} off-road (dist={:.3}, half={:.3})",
                        track.name,
                        slot,
                        closest.distance,
                        track.road_half_width
                    );
                }
            }
        }
    }
}
