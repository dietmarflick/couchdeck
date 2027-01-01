pub mod canvas;
#[cfg(target_os = "linux")]
pub mod drm;

use crate::games::air_hockey::{
    interpolate_air_hockey, GOAL_HALF_H, MALLET_RADIUS, PUCK_RADIUS, RINK_HALF_H, RINK_HALF_W,
};
use crate::games::top_down_racer::{
    format_time, interpolate_top_down_racer, CAR_HALF_LEN, CAR_HALF_WID, OPT_TRACK_ID,
};
use crate::tv::canvas::Canvas;
use protocol::tracks::{
    build_track, point_frame, TrackDefinition, TRACK_WORLD_HALF_H, TRACK_WORLD_HALF_W,
};
use protocol::{
    AirHockeyRenderState, GameId, GameOptionValue, GameRenderSnapshot, LobbyPhase, ObstacleShape,
    PlayerRole, RacePhase, TopDownRacerRenderState, TvViewSnapshot,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const LOGICAL_W: usize = 1280;
pub const LOGICAL_H: usize = 720;

/// Event-driven wakeup signal for the DRM/KMS TV thread so idle Lobby/QR screens
/// only redraw on state changes (~0% CPU) instead of rasterizing 60 times/sec.
#[derive(Default)]
pub struct TvWakeup {
    version: Mutex<u64>,
    cvar: Condvar,
}

impl TvWakeup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn notify(&self) {
        let mut v = self.version.lock().unwrap();
        *v = v.wrapping_add(1);
        self.cvar.notify_all();
    }

    pub fn current(&self) -> u64 {
        *self.version.lock().unwrap()
    }

    pub fn wait_for_change(&self, last_seen: u64, timeout: Duration) -> u64 {
        let guard = self.version.lock().unwrap();
        if *guard != last_seen {
            return *guard;
        }
        let (guard, _) = self.cvar.wait_timeout(guard, timeout).unwrap();
        *guard
    }
}

pub trait TvBackend: Send {
    fn name(&self) -> &'static str;
    fn present_xrgb8888(
        &mut self,
        width: usize,
        height: usize,
        pixels: &[u32],
    ) -> Result<(), String>;
    /// Disables HDMI output (DPMS/CRTC off) when entering standby.
    fn power_off(&mut self) {}
}

/// Headless in-memory framebuffer backend (used for `--headless`, tests, WSL2,
/// and automatic fallback when X11/Wayland holds DRM master).
pub struct HeadlessBackend {
    pub frames_presented: u64,
}

impl Default for HeadlessBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadlessBackend {
    pub fn new() -> Self {
        Self {
            frames_presented: 0,
        }
    }
}

impl TvBackend for HeadlessBackend {
    fn name(&self) -> &'static str {
        "headless"
    }

    fn present_xrgb8888(
        &mut self,
        _width: usize,
        _height: usize,
        _pixels: &[u32],
    ) -> Result<(), String> {
        self.frames_presented += 1;
        Ok(())
    }
}

/// Shared double-buffered scene state published by the 120 Hz simulation loop
/// and consumed by the 60 Hz TV render thread with smooth interpolation.
#[derive(Clone)]
pub struct TvSceneBuffer {
    pub prev_game: Option<GameRenderSnapshot>,
    pub curr: TvViewSnapshot,
    pub updated_at: Instant,
    pub sim_dt_secs: f32,
}

pub fn create_tv_backend(headless: bool, drm_device: Option<&str>) -> Box<dyn TvBackend> {
    if headless {
        tracing::info!("TV output using headless backend (--headless)");
        return Box::new(HeadlessBackend::new());
    }

    #[cfg(target_os = "linux")]
    {
        match drm::DrmBackend::open(drm_device) {
            Ok(backend) => return Box::new(backend),
            Err(err) => {
                tracing::warn!(
                    "DRM/KMS unavailable ({}); falling back to headless TV backend. \
                     If X11/Wayland holds DRM master, stop lightdm or view http://<host>:<port>/tv",
                    err
                );
            }
        }
    }

    let _ = drm_device;
    Box::new(HeadlessBackend::new())
}

/// Pre-rasterized static track surface cache so the non-scrolling track layer
/// is rendered once per track_id and blitted in <0.5ms per frame on Raspberry Pi 3+.
#[derive(Default)]
pub struct TrackSurfaceCache {
    cached_track_id: Option<u8>,
    pixels: Vec<u32>,
}

pub fn render_scene(canvas: &mut Canvas, scene: &TvSceneBuffer, alpha: f32) {
    let mut ephemeral = TrackSurfaceCache::default();
    render_scene_with_cache(canvas, scene, alpha, &mut ephemeral);
}

pub fn render_scene_with_cache(
    canvas: &mut Canvas,
    scene: &TvSceneBuffer,
    alpha: f32,
    track_cache: &mut TrackSurfaceCache,
) {
    canvas.clear(0x000A_0F1E);

    match scene.curr.lobby.phase {
        LobbyPhase::AwaitingHost | LobbyPhase::Lobby => render_lobby(canvas, &scene.curr),
        LobbyPhase::Playing => match &scene.curr.game {
            Some(GameRenderSnapshot::AirHockey(curr_ah)) => {
                let state = match &scene.prev_game {
                    Some(GameRenderSnapshot::AirHockey(prev_ah)) => {
                        interpolate_air_hockey(prev_ah, curr_ah, alpha)
                    }
                    _ => curr_ah.clone(),
                };
                render_air_hockey(canvas, &state);
            }
            Some(GameRenderSnapshot::TopDownRacer(curr_racer)) => {
                let state = match &scene.prev_game {
                    Some(GameRenderSnapshot::TopDownRacer(prev_racer)) => {
                        interpolate_top_down_racer(prev_racer, curr_racer, alpha)
                    }
                    _ => curr_racer.clone(),
                };
                render_top_down_racer(canvas, &state, track_cache);
            }
            None => render_lobby(canvas, &scene.curr),
        },
        LobbyPhase::PostGame => render_post_game(canvas, &scene.curr),
    }
}

fn render_lobby(canvas: &mut Canvas, snap: &TvViewSnapshot) {
    // Top title banner
    canvas.fill_rect(0, 0, LOGICAL_W as i32, 92, 0x0011_1930, 1.0);
    canvas.draw_text_centered("COUCHDECK", (LOGICAL_W / 2) as i32, 22, 6, 0x0038_BDF8);

    // Left column: QR Code panel
    canvas.fill_rect(70, 130, 500, 530, 0x0013_1C31, 1.0);
    canvas.stroke_rect(70, 130, 500, 530, 3, 0x0026_3656);

    if let Some(url) = &snap.qr_url {
        let caption = snap.qr_caption.as_deref().unwrap_or("SCAN TO CONNECT");
        canvas.draw_text_centered(caption, 320, 160, 3, 0x00F8_FAFC);
        canvas.draw_qr(url, 320, 395, 340);
        canvas.draw_text_centered(url, 320, 610, 2, 0x0094_A3B8);
    } else {
        canvas.draw_text_centered("INVITE QR HIDDEN", 320, 360, 3, 0x0094_A3B8);
        canvas.draw_text_centered("HOST CAN RE-ENABLE IT", 320, 405, 2, 0x0064_748B);
    }

    // Right column: Lobby Roster & Selected Game Options
    canvas.fill_rect(610, 130, 600, 530, 0x0013_1C31, 1.0);
    canvas.stroke_rect(610, 130, 600, 530, 3, 0x0026_3656);

    let game_title = format!("GAME: {}", snap.lobby.selected_game.display_name());
    canvas.draw_text(&game_title, 645, 155, 3, 0x00FB_BF24);

    let is_racer = snap.lobby.selected_game == GameId::TopDownRacer;

    canvas.draw_text("PLAYERS:", 645, 205, 3, 0x0038_BDF8);
    if snap.lobby.players.is_empty() {
        canvas.draw_text("WAITING FOR HOST...", 645, 250, 2, 0x0094_A3B8);
    } else {
        for (i, p) in snap.lobby.players.iter().enumerate() {
            let y = 248 + (i as i32) * 38;
            let text_x = if is_racer {
                canvas.fill_circle(658.0, y as f32 + 10.0, 10.0, p.car_color.rgb_u32(), 1.0);
                canvas.stroke_circle(658.0, y as f32 + 10.0, 10.0, 2.0, 0x00F8_FAFC, 0.85);
                680
            } else {
                645
            };
            let badge = if p.role == PlayerRole::Host {
                "[HOST]"
            } else {
                "[P]"
            };
            let line = format!("{} {}", badge, p.name);
            let color = if p.connected {
                0x00E2_E8F0
            } else {
                0x0064_748B
            };
            canvas.draw_text(&line, text_x, y, 2, color);
        }
    }

    let meta = snap
        .lobby
        .available_games
        .iter()
        .find(|g| g.id == snap.lobby.selected_game);

    canvas.draw_text("OPTIONS:", 645, 412, 3, 0x0038_BDF8);
    for (idx, (k, v)) in snap.lobby.current_options.iter().enumerate() {
        let y = 452 + (idx as i32) * 32;
        let (label, val_str) = if let Some(spec) =
            meta.and_then(|m| m.options.iter().find(|o| &o.key == k))
        {
            let pretty = match (&spec.kind, v) {
                (protocol::GameOptionKind::Choice { options, .. }, GameOptionValue::Choice(c)) => {
                    options
                        .get(*c as usize)
                        .cloned()
                        .unwrap_or_else(|| c.to_string())
                }
                (protocol::GameOptionKind::IntRange { unit, .. }, GameOptionValue::Int(n)) => {
                    format!("{}{}", n, unit)
                }
                (_, GameOptionValue::Int(n)) => n.to_string(),
                (_, GameOptionValue::Bool(b)) => b.to_string(),
                (_, GameOptionValue::Choice(c)) => c.to_string(),
            };
            (spec.label.clone(), pretty)
        } else {
            let raw = match v {
                GameOptionValue::Int(n) => n.to_string(),
                GameOptionValue::Bool(b) => b.to_string(),
                GameOptionValue::Choice(c) => c.to_string(),
            };
            (k.clone(), raw)
        };
        canvas.draw_text(&format!("{}: {}", label, val_str), 645, y, 2, 0x00CB_D5E1);
    }

    // Show live mini-track preview in the lobby when Top-Down Racer is selected
    if is_racer {
        let track_id = match snap.lobby.current_options.get(OPT_TRACK_ID) {
            Some(GameOptionValue::Choice(id)) => *id,
            _ => 1,
        };
        let track = build_track(track_id);
        render_track_minimap(canvas, &track, 965, 420, 220, 140);
    }

    if let Some(reason) = &snap.lobby.start_block_reason {
        canvas.draw_text(reason, 645, 610, 2, 0x00F9_7316);
    } else {
        canvas.draw_text("READY! HOST CAN START.", 645, 610, 2, 0x0022_C55E);
    }
}

fn render_track_minimap(
    canvas: &mut Canvas,
    track: &TrackDefinition,
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
) {
    canvas.fill_rect(ox, oy, w, h, 0x000D_261A, 1.0);
    canvas.stroke_rect(ox, oy, w, h, 2, 0x0033_4155);

    let pad = 14.0_f32;
    let scale_x = (w as f32 - pad * 2.0) / (2.0 * TRACK_WORLD_HALF_W);
    let scale_y = (h as f32 - pad * 2.0) / (2.0 * TRACK_WORLD_HALF_H);
    let scale = scale_x.min(scale_y);
    let cx = ox as f32 + w as f32 * 0.5;
    let cy = oy as f32 + h as f32 * 0.5;

    let n = track.points.len();
    let road_r = (track.road_half_width * scale).max(3.5);
    for i in (0..n).step_by(2) {
        let a = track.points[i];
        let b = track.points[(i + 2) % n];
        canvas.fill_capsule(
            cx + a.x * scale,
            cy + a.y * scale,
            cx + b.x * scale,
            cy + b.y * scale,
            road_r,
            0x0047_5569,
            1.0,
        );
    }
    // Start/finish marker
    let sp = track.points[track.start_index];
    let (_tx, _ty, nx, ny) = point_frame(track, track.start_index);
    let sx = cx + sp.x * scale;
    let sy = cy + sp.y * scale;
    canvas.draw_line(
        sx - nx * road_r,
        sy - ny * road_r,
        sx + nx * road_r,
        sy + ny * road_r,
        3.0,
        0x00FA_CC15,
        1.0,
    );
}

fn render_air_hockey(canvas: &mut Canvas, state: &AirHockeyRenderState) {
    // Top HUD bar (72px tall)
    canvas.fill_rect(0, 0, LOGICAL_W as i32, 72, 0x000F_172A, 1.0);
    canvas.draw_text(&state.left_name, 40, 22, 3, 0x0022_D3EE);
    let score_str = format!("{}  -  {}", state.score_left, state.score_right);
    canvas.draw_text_centered(&score_str, (LOGICAL_W / 2) as i32, 16, 5, 0x00F8_FAFC);
    let secs = state.remaining_secs.ceil().max(0.0) as u32;
    let timer_str = format!("{:02}:{:02}", secs / 60, secs % 60);
    canvas.draw_text(&timer_str, (LOGICAL_W - 220) as i32, 22, 3, 0x00FB_BF24);

    // Rink viewport (2:1 aspect centered in remaining 1280x648 area)
    let rink_w = 1160.0_f32;
    let rink_h = 580.0_f32;
    let rink_ox = (LOGICAL_W as f32 - rink_w) * 0.5;
    let rink_oy = 72.0 + ((LOGICAL_H as f32 - 72.0) - rink_h) * 0.5;
    let scale = rink_w / (2.0 * RINK_HALF_W);

    let to_px = |wx: f32, wy: f32| -> (f32, f32) {
        (
            rink_ox + (wx + RINK_HALF_W) * scale,
            rink_oy + (wy + RINK_HALF_H) * scale,
        )
    };

    // Rink ice surface & glowing border
    canvas.fill_rect(
        rink_ox as i32,
        rink_oy as i32,
        rink_w as i32,
        rink_h as i32,
        0x000E_172B,
        1.0,
    );
    canvas.stroke_rect(
        rink_ox as i32,
        rink_oy as i32,
        rink_w as i32,
        rink_h as i32,
        6,
        0x0033_4155,
    );

    // Centerline & faceoff circle
    let (cx, cy) = to_px(0.0, 0.0);
    canvas.fill_rect(
        cx as i32 - 2,
        rink_oy as i32 + 6,
        4,
        rink_h as i32 - 12,
        0x001E_3A5F,
        1.0,
    );
    canvas.stroke_circle(cx, cy, 0.16 * scale, 4.0, 0x001E_3A5F, 0.9);

    // Goal mouths (glowing cyan / magenta pockets)
    let goal_h_px = (GOAL_HALF_H * 2.0 * scale) as i32;
    let goal_top = (cy - GOAL_HALF_H * scale) as i32;
    canvas.fill_rect(
        rink_ox as i32 - 4,
        goal_top,
        10,
        goal_h_px,
        0x0022_D3EE,
        0.95,
    );
    canvas.fill_rect(
        (rink_ox + rink_w) as i32 - 6,
        goal_top,
        10,
        goal_h_px,
        0x00F4_3F5E,
        0.95,
    );

    // Moving obstacles
    for obs in &state.obstacles {
        let (ox, oy) = to_px(obs.x, obs.y);
        let r = obs.radius * scale;
        match obs.shape {
            ObstacleShape::Circle => {
                canvas.fill_circle(ox, oy, r, 0x00A8_55F7, 0.92);
                canvas.stroke_circle(ox, oy, r, 3.0, 0x00E9_D5FF, 0.9);
            }
            ObstacleShape::Square => {
                canvas.fill_rotated_square(ox, oy, r * 0.88, obs.angle, 0x00FB_BF24);
            }
            ObstacleShape::Triangle => {
                canvas.fill_rotated_triangle(ox, oy, r * 1.12, obs.angle, 0x0010_B981);
            }
        }
    }

    // Left mallet (Cyan + speed-scaled glow ring)
    let (lx, ly) = to_px(state.left_x, state.left_y);
    let mr = MALLET_RADIUS * scale;
    let lglow = (state.left_speed / 3.0).clamp(0.0, 1.0);
    if lglow > 0.05 {
        canvas.stroke_circle(
            lx,
            ly,
            mr + 5.0 + lglow * 8.0,
            4.0,
            0x0022_D3EE,
            0.35 + lglow * 0.45,
        );
    }
    canvas.fill_circle(lx, ly, mr, 0x0006_B6D4, 1.0);
    canvas.fill_circle(lx, ly, mr * 0.48, 0x00EC_FEFF, 0.9);

    // Right mallet (Magenta + speed-scaled glow ring)
    let (rx, ry) = to_px(state.right_x, state.right_y);
    let rglow = (state.right_speed / 3.0).clamp(0.0, 1.0);
    if rglow > 0.05 {
        canvas.stroke_circle(
            rx,
            ry,
            mr + 5.0 + rglow * 8.0,
            4.0,
            0x00F4_3F5E,
            0.35 + rglow * 0.45,
        );
    }
    canvas.fill_circle(rx, ry, mr, 0x00E1_1D48, 1.0);
    canvas.fill_circle(rx, ry, mr * 0.48, 0x00FF_F1F2, 0.9);

    // Metallic puck
    let (px, py) = to_px(state.puck_x, state.puck_y);
    let pr = PUCK_RADIUS * scale;
    canvas.fill_circle(px, py, pr, 0x00CB_D5E1, 1.0);
    canvas.stroke_circle(px, py, pr * 0.72, 3.0, 0x00F8_FAFC, 0.9);
}

fn track_viewport() -> (f32, f32, f32) {
    let arena_w = LOGICAL_W as f32 - 32.0;
    let arena_h = (LOGICAL_H as f32 - 72.0) - 24.0;
    let scale = (arena_w / (2.0 * TRACK_WORLD_HALF_W)).min(arena_h / (2.0 * TRACK_WORLD_HALF_H));
    let cx = LOGICAL_W as f32 * 0.5;
    let cy = 72.0 + (LOGICAL_H as f32 - 72.0) * 0.5;
    (cx, cy, scale)
}

fn rasterize_track_background(track: &TrackDefinition) -> Vec<u32> {
    let mut bg = Canvas::new(LOGICAL_W, LOGICAL_H);
    // Rich dark arcade turf with subtle vertical mowing bands
    bg.clear(0x000F_2E1D);
    for strip in (0..LOGICAL_W as i32).step_by(64) {
        bg.fill_rect(strip, 72, 32, (LOGICAL_H - 72) as i32, 0x0013_3824, 1.0);
    }

    let (cx, cy, scale) = track_viewport();
    let to_px = |wx: f32, wy: f32| -> (f32, f32) { (cx + wx * scale, cy + wy * scale) };
    let n = track.points.len();
    let curb_r = (track.road_half_width + track.curb_width) * scale;
    let road_r = track.road_half_width * scale;

    // 1. Outer dark gravel rim
    for i in 0..n {
        let (ax, ay) = to_px(track.points[i].x, track.points[i].y);
        let (bx, by) = to_px(track.points[(i + 1) % n].x, track.points[(i + 1) % n].y);
        bg.fill_capsule(ax, ay, bx, by, curb_r + 3.0, 0x0009_1B12, 1.0);
    }

    // 2. Alternating red/white racing curbs
    for i in 0..n {
        let (ax, ay) = to_px(track.points[i].x, track.points[i].y);
        let (bx, by) = to_px(track.points[(i + 1) % n].x, track.points[(i + 1) % n].y);
        let curb_col = if (i / 3) % 2 == 0 {
            0x00DC_2626
        } else {
            0x00F1_F5F9
        };
        bg.fill_capsule(ax, ay, bx, by, curb_r, curb_col, 1.0);
    }

    // 3. Smooth dark asphalt surface
    for i in 0..n {
        let (ax, ay) = to_px(track.points[i].x, track.points[i].y);
        let (bx, by) = to_px(track.points[(i + 1) % n].x, track.points[(i + 1) % n].y);
        bg.fill_capsule(ax, ay, bx, by, road_r, 0x0026_3040, 1.0);
    }

    // 4. Subtle dashed centerline
    for i in (0..n).step_by(4) {
        let (ax, ay) = to_px(track.points[i].x, track.points[i].y);
        let (bx, by) = to_px(track.points[(i + 2) % n].x, track.points[(i + 2) % n].y);
        bg.draw_line(ax, ay, bx, by, 2.5, 0x0047_5569, 0.75);
    }

    // 5. Checkered start/finish line across asphalt
    let sp = track.points[track.start_index];
    let (tx, ty, nx, ny) = point_frame(track, track.start_index);
    let (sx, sy) = to_px(sp.x, sp.y);
    let angle = ty.atan2(tx);
    let checks = 8;
    let strip_w = (road_r * 2.0) / checks as f32;
    for row in 0..2 {
        let along = (row as f32 - 0.5) * 7.0;
        for col in 0..checks {
            let across = -road_r + (col as f32 + 0.5) * strip_w;
            let px = sx + tx * along + nx * across;
            let py = sy + ty * along + ny * across;
            let rgb = if (row + col) % 2 == 0 {
                0x00F8_FAFC
            } else {
                0x000F_172A
            };
            bg.fill_rotated_rect(px, py, 3.5, strip_w * 0.5, angle, rgb, 1.0);
        }
    }

    // 6. Forward direction arrow just ahead of start/finish (like the user's sketch!)
    let arrow_idx = (track.start_index + 5) % n;
    let ap = track.points[arrow_idx];
    let (atx, aty, anx, any) = point_frame(track, arrow_idx);
    let (ax, ay) = to_px(ap.x, ap.y);
    let tail_x = ax - atx * 16.0;
    let tail_y = ay - aty * 16.0;
    let tip_x = ax + atx * 18.0;
    let tip_y = ay + aty * 18.0;
    bg.draw_line(tail_x, tail_y, tip_x, tip_y, 4.0, 0x00FB_BF24, 0.9);
    bg.draw_line(
        tip_x,
        tip_y,
        tip_x - atx * 10.0 + anx * 8.0,
        tip_y - aty * 10.0 + any * 8.0,
        4.0,
        0x00FB_BF24,
        0.9,
    );
    bg.draw_line(
        tip_x,
        tip_y,
        tip_x - atx * 10.0 - anx * 8.0,
        tip_y - aty * 10.0 - any * 8.0,
        4.0,
        0x00FB_BF24,
        0.9,
    );

    bg.pixels
}

fn render_top_down_racer(
    canvas: &mut Canvas,
    state: &TopDownRacerRenderState,
    track_cache: &mut TrackSurfaceCache,
) {
    let track = build_track(state.track_id);
    if track_cache.cached_track_id != Some(state.track_id)
        || track_cache.pixels.len() != canvas.pixels.len()
    {
        track_cache.pixels = rasterize_track_background(&track);
        track_cache.cached_track_id = Some(state.track_id);
    }
    canvas.pixels.copy_from_slice(&track_cache.pixels);

    // Top HUD bar (72px tall)
    canvas.fill_rect(0, 0, LOGICAL_W as i32, 72, 0x000F_172A, 1.0);
    canvas.draw_text(&track.name, 24, 14, 3, 0x00FB_BF24);
    let mode_tag = if state.time_trial {
        format!("TIME TRIAL - {} LAPS", state.total_laps)
    } else {
        format!("{} LAPS", state.total_laps)
    };
    canvas.draw_text(&mode_tag, 24, 44, 2, 0x0094_A3B8);

    // Center live timer
    let clock = format_time(state.race_elapsed_secs);
    canvas.draw_text_centered(&clock, (LOGICAL_W / 2) as i32, 20, 4, 0x00F8_FAFC);

    // Right side: color-coded live racer standings
    let mut ranked = state.cars.clone();
    ranked.sort_by_key(|c| c.placement);
    let start_x = if ranked.len() <= 2 { 820 } else { 720 };
    let slot_w = if ranked.len() <= 2 { 210 } else { 136 };
    for (idx, car) in ranked.iter().take(4).enumerate() {
        let bx = start_x + (idx as i32) * slot_w;
        canvas.fill_circle(bx as f32 + 10.0, 26.0, 8.0, car.color.rgb_u32(), 1.0);
        let short_name: String = car.name.chars().take(6).collect();
        canvas.draw_text(&short_name, bx + 24, 14, 2, 0x00F8_FAFC);
        let sub = if state.time_trial {
            if let Some(best) = car.best_lap_secs {
                format!("L{}/{} B:{}", car.lap, state.total_laps, format_time(best))
            } else {
                format!("LAP {}/{}", car.lap, state.total_laps)
            }
        } else {
            format!("P{} L{}/{}", car.placement, car.lap, state.total_laps)
        };
        canvas.draw_text(&sub, bx + 24, 38, 2, 0x0094_A3B8);
    }

    // Draw all cars
    let (cx, cy, scale) = track_viewport();
    let half_l = CAR_HALF_LEN * scale;
    let half_w = CAR_HALF_WID * scale;

    for car in &state.cars {
        let px = cx + car.x * scale;
        let py = cy + car.y * scale;
        let (s, c) = car.heading.sin_cos();

        // Off-track dust trail when driving on grass
        if !car.on_track && car.speed.abs() > 0.04 {
            let dust_x = px - c * (half_l + 6.0);
            let dust_y = py - s * (half_l + 6.0);
            canvas.fill_circle(dust_x, dust_y, 5.0, 0x00A3_E635, 0.45);
        }

        // Ground drop shadow
        canvas.fill_rotated_rect(
            px + 3.0,
            py + 3.0,
            half_l + 1.0,
            half_w + 1.0,
            car.heading,
            0x0002_0617,
            0.55,
        );

        // 4 dark wheels tucked at corners
        for (wx, wy) in [
            (half_l * 0.58, half_w * 0.95),
            (half_l * 0.58, -half_w * 0.95),
            (-half_l * 0.58, half_w * 0.95),
            (-half_l * 0.58, -half_w * 0.95),
        ] {
            let gx = px + c * wx - s * wy;
            let gy = py + s * wx + c * wy;
            canvas.fill_rotated_rect(gx, gy, 4.2, 2.3, car.heading, 0x0009_0D16, 1.0);
        }

        // Main colored car chassis
        canvas.fill_rotated_rect(
            px,
            py,
            half_l,
            half_w,
            car.heading,
            car.color.rgb_u32(),
            1.0,
        );

        // Center racing stripe
        let stripe_col = if car.color == protocol::CarColor::White {
            0x000F_172A
        } else {
            0x00F8_FAFC
        };
        canvas.fill_rotated_rect(
            px,
            py,
            half_l * 0.85,
            half_w * 0.22,
            car.heading,
            stripe_col,
            0.85,
        );

        // Dark tinted windshield slightly forward of center (makes heading unmistakable!)
        let ws_x = px + c * (half_l * 0.18);
        let ws_y = py + s * (half_l * 0.18);
        canvas.fill_rotated_rect(
            ws_x,
            ws_y,
            half_l * 0.30,
            half_w * 0.68,
            car.heading,
            0x000F_172A,
            0.92,
        );

        // Headlights on front nose
        for side in [-1.0_f32, 1.0_f32] {
            let hl_x = px + c * (half_l * 0.88) - s * (side * half_w * 0.55);
            let hl_y = py + s * (half_l * 0.88) + c * (side * half_w * 0.55);
            canvas.fill_circle(hl_x, hl_y, 2.0, 0x00FE_F08A, 0.95);
        }

        // Reverse/brake lights on tail
        if car.speed < -0.02 {
            for side in [-1.0_f32, 1.0_f32] {
                let tl_x = px - c * (half_l * 0.90) - s * (side * half_w * 0.55);
                let tl_y = py - s * (half_l * 0.90) + c * (side * half_w * 0.55);
                canvas.fill_circle(tl_x, tl_y, 2.6, 0x00FF_3333, 1.0);
            }
        }
    }

    // Countdown light bar overlay during 3..2..1
    if state.phase == RacePhase::Countdown {
        let box_w = 280;
        let box_h = 110;
        let bx = (LOGICAL_W as i32 - box_w) / 2;
        let by = 110;
        canvas.fill_rect(bx, by, box_w, box_h, 0x0009_0D16, 0.88);
        canvas.stroke_rect(bx, by, box_w, box_h, 3, 0x0033_4155);

        let count = state.countdown_secs.ceil().clamp(1.0, 3.0) as i32;
        let lit = 4 - count; // 3 -> 1 light, 2 -> 2 lights, 1 -> 3 lights
        for i in 0..3 {
            let lx = bx as f32 + 65.0 + (i as f32) * 75.0;
            let ly = by as f32 + 42.0;
            let col = if i < lit { 0x00EF_4444 } else { 0x001E_293B };
            canvas.fill_circle(lx, ly, 20.0, col, 1.0);
            canvas.stroke_circle(lx, ly, 20.0, 2.0, 0x0047_5569, 0.9);
        }
        canvas.draw_text_centered(
            &format!("READY... {}", count),
            (LOGICAL_W / 2) as i32,
            by + 78,
            3,
            0x00FB_BF24,
        );
    }
}

fn render_post_game(canvas: &mut Canvas, snap: &TvViewSnapshot) {
    canvas.draw_text_centered(
        "MATCH COMPLETE",
        (LOGICAL_W / 2) as i32,
        180,
        6,
        0x00FB_BF24,
    );
    if let Some(outcome) = &snap.outcome {
        canvas.draw_text_centered(
            &outcome.summary,
            (LOGICAL_W / 2) as i32,
            310,
            4,
            0x00F8_FAFC,
        );
    }
    canvas.draw_text_centered(
        "HOST CAN RETURN TO LOBBY",
        (LOGICAL_W / 2) as i32,
        450,
        3,
        0x0094_A3B8,
    );
}

pub fn power_off_hdmi_standby(headless: bool, drm_device: Option<&str>) {
    if headless {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        drm::DrmBackend::power_off_standby(drm_device);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = drm_device;
    }
}

/// Spawns the native DRM/KMS TV render thread when not running headless.
///
/// - In `--headless` mode, returns `None` immediately (zero CPU overhead, since
///   `/tv` renders directly in the browser from `/ws/tv` JSON).
/// - On DRM/KMS, sleeps on `wakeup` whenever not actively playing (redrawing only
///   when lobby/QR state changes), and runs at smooth 60 Hz during active matches.
/// - When `power_off_on_stop` is true on shutdown, powers off HDMI (CRTC/DPMS off).
pub fn spawn_tv_thread(
    headless: bool,
    drm_device: Option<String>,
    scene: Arc<RwLock<TvSceneBuffer>>,
    wakeup: Arc<TvWakeup>,
    running: Arc<AtomicBool>,
    power_off_on_stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    if headless {
        tracing::info!("TV output using headless mode (--headless; /tv renders in browser)");
        return None;
    }

    let handle = thread::Builder::new()
        .name("couchdeck-tv-render".into())
        .spawn(move || {
            let mut backend = create_tv_backend(false, drm_device.as_deref());
            if backend.name() == "headless" {
                tracing::info!(
                    "No DRM/KMS display active; pausing native TV rasterizer (/tv remains live)"
                );
                while running.load(Ordering::Relaxed) {
                    let cur = wakeup.current();
                    let _ = wakeup.wait_for_change(cur, Duration::from_secs(1));
                }
                return;
            }

            let mut canvas = Canvas::new(LOGICAL_W, LOGICAL_H);
            let mut track_cache = TrackSurfaceCache::default();
            let frame_duration = Duration::from_micros(16_667); // 60 Hz
            let mut last_rendered_version: Option<u64> = None;

            tracing::info!("TV render loop started (backend={})", backend.name());

            while running.load(Ordering::Relaxed) {
                let frame_start = Instant::now();
                let current_version = wakeup.current();
                let snapshot = { scene.read().unwrap().clone() };
                let is_playing = snapshot.curr.lobby.phase == LobbyPhase::Playing;

                if is_playing || last_rendered_version != Some(current_version) {
                    let elapsed = snapshot.updated_at.elapsed().as_secs_f32();
                    let alpha = if is_playing && snapshot.sim_dt_secs > 1e-6 {
                        (elapsed / snapshot.sim_dt_secs).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };

                    render_scene_with_cache(&mut canvas, &snapshot, alpha, &mut track_cache);
                    if let Err(err) = backend.present_xrgb8888(LOGICAL_W, LOGICAL_H, &canvas.pixels)
                    {
                        tracing::warn!("TV present error ({}); stopping native DRM presenter", err);
                        break;
                    }
                    last_rendered_version = Some(current_version);
                }

                if is_playing {
                    let spent = frame_start.elapsed();
                    if let Some(remaining) = frame_duration.checked_sub(spent) {
                        thread::sleep(remaining);
                    }
                } else {
                    // Event-driven sleep while showing static Lobby/QR/PostGame screen (~0% CPU)
                    let _ = wakeup.wait_for_change(current_version, Duration::from_millis(500));
                }
            }

            if power_off_on_stop.load(Ordering::Relaxed) {
                backend.power_off();
                tracing::info!("TV render thread stopped and HDMI display powered off");
            } else {
                tracing::info!("TV render thread stopped");
            }
        })
        .expect("failed to spawn TV render thread");

    Some(handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::air_hockey::AirHockeyGame;
    use crate::games::{GameRegistry, Minigame, PlayerSlot};
    use crate::lobby::LobbyState;
    use protocol::PlayerId;

    #[test]
    fn tv_renderer_renders_lobby_qr_and_air_hockey_frames_headless() {
        let lobby = LobbyState::with_tokens("HOSTTEST", "JOINTEST");
        let (qr_url, qr_caption) = lobby.active_qr("http://192.168.1.50:8080");
        let scene = TvSceneBuffer {
            prev_game: None,
            curr: TvViewSnapshot {
                engine_running: true,
                lobby: lobby.snapshot(),
                qr_url,
                qr_caption,
                game: None,
                outcome: None,
            },
            updated_at: Instant::now(),
            sim_dt_secs: 1.0 / 120.0,
        };

        let mut canvas = Canvas::new(LOGICAL_W, LOGICAL_H);
        let mut backend = HeadlessBackend::new();
        render_scene(&mut canvas, &scene, 0.5);
        backend
            .present_xrgb8888(LOGICAL_W, LOGICAL_H, &canvas.pixels)
            .unwrap();
        assert_eq!(backend.frames_presented, 1);
        assert!(
            canvas.pixels.contains(&0x00F8_FAFC),
            "expected bright QR card pixels in lobby frame"
        );

        // Now render an Air Hockey match frame
        let mut game = AirHockeyGame::with_seed(1);
        let slots = vec![
            PlayerSlot {
                id: PlayerId(1),
                name: "P1".into(),
                seat: 0,
                car_color: protocol::CarColor::Cyan,
            },
            PlayerSlot {
                id: PlayerId(2),
                name: "P2".into(),
                seat: 1,
                car_color: protocol::CarColor::Red,
            },
        ];
        game.start(
            &slots,
            &GameRegistry::default_options(protocol::GameId::AirHockey),
        )
        .unwrap();
        let mut playing_scene = scene;
        playing_scene.curr.lobby.phase = LobbyPhase::Playing;
        playing_scene.curr.game = Some(game.render_snapshot());
        render_scene(&mut canvas, &playing_scene, 0.5);
        assert!(
            canvas.pixels.contains(&0x0006_B6D4),
            "expected left cyan mallet pixels in Air Hockey frame"
        );
    }

    #[test]
    fn tv_renderer_renders_top_down_racer_lobby_and_race_frames_headless() {
        let mut lobby = LobbyState::with_tokens("HOSTTEST", "JOINTEST");
        let host = lobby.connect("HOSTTEST", None).unwrap();
        lobby.set_name(host.player_id, "Dietmar").unwrap();
        lobby
            .select_game(host.player_id, GameId::TopDownRacer)
            .unwrap();
        lobby
            .set_car_color(host.player_id, protocol::CarColor::Yellow)
            .unwrap();

        let (qr_url, qr_caption) = lobby.active_qr("http://192.168.1.50:8080");
        let mut scene = TvSceneBuffer {
            prev_game: None,
            curr: TvViewSnapshot {
                engine_running: true,
                lobby: lobby.snapshot(),
                qr_url,
                qr_caption,
                game: None,
                outcome: None,
            },
            updated_at: Instant::now(),
            sim_dt_secs: 1.0 / 120.0,
        };

        let mut canvas = Canvas::new(LOGICAL_W, LOGICAL_H);
        let mut cache = TrackSurfaceCache::default();
        render_scene_with_cache(&mut canvas, &scene, 0.5, &mut cache);
        assert!(
            canvas
                .pixels
                .contains(&protocol::CarColor::Yellow.rgb_u32()),
            "expected player car color swatch in Top-Down Racer lobby"
        );

        let mut racer = crate::games::top_down_racer::TopDownRacerGame::new();
        let slots = lobby.start_game(host.player_id).unwrap();
        racer.start(&slots, &lobby.current_options).unwrap();
        scene.curr.lobby.phase = LobbyPhase::Playing;
        scene.curr.game = Some(racer.render_snapshot());
        render_scene_with_cache(&mut canvas, &scene, 0.5, &mut cache);
        assert!(
            canvas.pixels.contains(&0x0026_3040),
            "expected asphalt pixels in Top-Down Racer frame"
        );
        assert!(
            canvas
                .pixels
                .contains(&protocol::CarColor::Yellow.rgb_u32()),
            "expected yellow car pixels in Top-Down Racer frame"
        );
    }
}
