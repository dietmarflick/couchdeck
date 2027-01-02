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
    AirHockeyImpactKind, AirHockeyRenderState, BattleshipPhase, BattleshipRenderState,
    DisplayCalibration, GameId, GameOptionValue, GameRenderSnapshot, LobbyPhase, MatchPhase,
    ObstacleShape, PlacedShip, PublicCell, RacePhase, ShipOrientation, ShotOutcome, Side,
    TopDownRacerRenderState, TvViewSnapshot,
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

/// Computes the calibrated safe-area destination rectangle `(left, top, width, height)`
/// inside a physical framebuffer of size `dst_w x dst_h`.
pub fn compute_calibrated_viewport(
    dst_w: usize,
    dst_h: usize,
    cal: DisplayCalibration,
) -> (usize, usize, usize, usize) {
    if dst_w == 0 || dst_h == 0 {
        return (0, 0, 0, 0);
    }
    let c = cal.clamped();
    let ml = (dst_w * c.left_tenths as usize) / 1000;
    let mr = (dst_w * c.right_tenths as usize) / 1000;
    let mt = (dst_h * c.top_tenths as usize) / 1000;
    let mb = (dst_h * c.bottom_tenths as usize) / 1000;
    let inner_w = dst_w.saturating_sub(ml + mr).max(1);
    let inner_h = dst_h.saturating_sub(mt + mb).max(1);
    (ml, mt, inner_w, inner_h)
}

pub trait TvBackend: Send {
    fn name(&self) -> &'static str;
    fn present_xrgb8888(
        &mut self,
        width: usize,
        height: usize,
        pixels: &[u32],
        calibration: DisplayCalibration,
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
        _calibration: DisplayCalibration,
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

/// Pre-rasterized static track & rink surface caches so non-scrolling layers
/// are rendered once and blitted in <0.5ms per frame on Raspberry Pi 3+.
#[derive(Default)]
pub struct TrackSurfaceCache {
    cached_track_id: Option<u8>,
    pixels: Vec<u32>,
    rink_pixels: Vec<u32>,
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

    if scene.curr.calibrating && scene.curr.lobby.phase != LobbyPhase::Playing {
        render_calibration(canvas, scene.curr.calibration);
        return;
    }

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
                render_air_hockey(canvas, &state, track_cache);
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
            Some(GameRenderSnapshot::Battleship(bs)) => {
                render_battleship(canvas, bs);
            }
            None => render_lobby(canvas, &scene.curr),
        },
        LobbyPhase::PostGame => render_post_game(canvas, &scene.curr),
    }
}

fn render_calibration(canvas: &mut Canvas, cal: DisplayCalibration) {
    let w = LOGICAL_W as i32;
    let h = LOGICAL_H as i32;
    canvas.clear(0x0007_1022);

    // Subtle alignment grid
    for gx in (80..w).step_by(80) {
        canvas.fill_rect(gx, 0, 1, h, 0x0013_2340, 1.0);
    }
    for gy in (80..h).step_by(80) {
        canvas.fill_rect(0, gy, w, 1, 0x0013_2340, 1.0);
    }

    // Exact outer edge neon yellow frame (pixels 0..w-1, 0..h-1)
    canvas.stroke_rect(0, 0, w, h, 4, 0x00FA_CC15);
    // Inner cyan reference border 18px inside
    canvas.stroke_rect(18, 18, w - 36, h - 36, 2, 0x0022_D3EE);

    // Bold corner L-brackets pointing to all 4 corners
    let blen = 74;
    let bth = 8;
    canvas.fill_rect(0, 0, blen, bth, 0x0022_D3EE, 1.0);
    canvas.fill_rect(0, 0, bth, blen, 0x0022_D3EE, 1.0);
    canvas.fill_rect(w - blen, 0, blen, bth, 0x0022_D3EE, 1.0);
    canvas.fill_rect(w - bth, 0, bth, blen, 0x0022_D3EE, 1.0);
    canvas.fill_rect(0, h - bth, blen, bth, 0x0022_D3EE, 1.0);
    canvas.fill_rect(0, h - blen, bth, blen, 0x0022_D3EE, 1.0);
    canvas.fill_rect(w - blen, h - bth, blen, bth, 0x0022_D3EE, 1.0);
    canvas.fill_rect(w - bth, h - blen, bth, blen, 0x0022_D3EE, 1.0);

    // Edge-touching arrowheads on all 4 sides
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    canvas.draw_line(cx, 56.0, cx, 6.0, 5.0, 0x00FA_CC15, 1.0);
    canvas.draw_line(cx - 18.0, 24.0, cx, 4.0, 5.0, 0x00FA_CC15, 1.0);
    canvas.draw_line(cx + 18.0, 24.0, cx, 4.0, 5.0, 0x00FA_CC15, 1.0);
    canvas.draw_text_centered("TOP", w / 2, 66, 2, 0x00FA_CC15);

    canvas.draw_line(
        cx,
        h as f32 - 56.0,
        cx,
        h as f32 - 6.0,
        5.0,
        0x00FA_CC15,
        1.0,
    );
    canvas.draw_line(
        cx - 18.0,
        h as f32 - 24.0,
        cx,
        h as f32 - 4.0,
        5.0,
        0x00FA_CC15,
        1.0,
    );
    canvas.draw_line(
        cx + 18.0,
        h as f32 - 24.0,
        cx,
        h as f32 - 4.0,
        5.0,
        0x00FA_CC15,
        1.0,
    );
    canvas.draw_text_centered("BOTTOM", w / 2, h - 84, 2, 0x00FA_CC15);

    canvas.draw_line(56.0, cy, 6.0, cy, 5.0, 0x00FA_CC15, 1.0);
    canvas.draw_line(24.0, cy - 18.0, 4.0, cy, 5.0, 0x00FA_CC15, 1.0);
    canvas.draw_line(24.0, cy + 18.0, 4.0, cy, 5.0, 0x00FA_CC15, 1.0);
    canvas.draw_text("LEFT", 66, (h / 2) - 8, 2, 0x00FA_CC15);

    canvas.draw_line(
        w as f32 - 56.0,
        cy,
        w as f32 - 6.0,
        cy,
        5.0,
        0x00FA_CC15,
        1.0,
    );
    canvas.draw_line(
        w as f32 - 24.0,
        cy - 18.0,
        w as f32 - 4.0,
        cy,
        5.0,
        0x00FA_CC15,
        1.0,
    );
    canvas.draw_line(
        w as f32 - 24.0,
        cy + 18.0,
        w as f32 - 4.0,
        cy,
        5.0,
        0x00FA_CC15,
        1.0,
    );
    canvas.draw_text("RIGHT", w - 132, (h / 2) - 8, 2, 0x00FA_CC15);

    // Center info card
    let card_w = 680;
    let card_h = 260;
    let bx = (w - card_w) / 2;
    let by = (h - card_h) / 2;
    canvas.fill_rect(bx, by, card_w, card_h, 0x000D_162B, 0.94);
    canvas.stroke_rect(bx, by, card_w, card_h, 3, 0x0038_BDF8);
    canvas.draw_text_centered("TV SCREEN CALIBRATION", w / 2, by + 28, 4, 0x0038_BDF8);
    canvas.draw_text_centered(
        "ADJUST ON PHONE UNTIL ALL 4 YELLOW EDGES ARE VISIBLE",
        w / 2,
        by + 88,
        2,
        0x00E2_E8F0,
    );
    let fmt_pct = |t: u16| format!("{}.{}%", t / 10, t % 10);
    let row1 = format!(
        "TOP: {}    BOTTOM: {}",
        fmt_pct(cal.top_tenths),
        fmt_pct(cal.bottom_tenths)
    );
    let row2 = format!(
        "LEFT: {}    RIGHT: {}",
        fmt_pct(cal.left_tenths),
        fmt_pct(cal.right_tenths)
    );
    canvas.draw_text_centered(&row1, w / 2, by + 142, 3, 0x00FA_CC15);
    canvas.draw_text_centered(&row2, w / 2, by + 184, 3, 0x00FA_CC15);
    canvas.draw_text_centered(
        "TAP SAVE & DONE ON PHONE WHEN FINISHED",
        w / 2,
        by + 228,
        2,
        0x0094_A3B8,
    );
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
        canvas.draw_text_centered("ANY PLAYER CAN RE-ENABLE IT", 320, 405, 2, 0x0064_748B);
    }

    // Right column: Lobby Roster & Selected Game Options
    canvas.fill_rect(610, 130, 600, 530, 0x0013_1C31, 1.0);
    canvas.stroke_rect(610, 130, 600, 530, 3, 0x0026_3656);

    let game_title = format!("GAME: {}", snap.lobby.selected_game.display_name());
    canvas.draw_text(&game_title, 645, 155, 3, 0x00FB_BF24);

    let is_racer = snap.lobby.selected_game == GameId::TopDownRacer;

    canvas.draw_text("PLAYERS:", 645, 205, 3, 0x0038_BDF8);
    if snap.lobby.players.is_empty() {
        canvas.draw_text("WAITING FOR PLAYERS...", 645, 250, 2, 0x0094_A3B8);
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
            let line = format!("[P{}] {}", i + 1, p.name);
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
    } else if snap.lobby.selected_game == GameId::Battleship && snap.lobby.players.len() == 1 {
        canvas.draw_text(
            "READY! TAP START VS. AI ON PHONE.",
            645,
            610,
            2,
            0x0022_C55E,
        );
    } else {
        canvas.draw_text("READY! ANY PLAYER CAN START.", 645, 610, 2, 0x0022_C55E);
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

fn blend_rgb(a: u32, b: u32, t: f32) -> u32 {
    let f = t.clamp(0.0, 1.0);
    let ar = ((a >> 16) & 0xFF) as f32;
    let ag = ((a >> 8) & 0xFF) as f32;
    let ab = (a & 0xFF) as f32;
    let br = ((b >> 16) & 0xFF) as f32;
    let bg = ((b >> 8) & 0xFF) as f32;
    let bb = (b & 0xFF) as f32;
    let r = (ar + (br - ar) * f) as u32;
    let g = (ag + (bg - ag) * f) as u32;
    let bl = (ab + (bb - ab) * f) as u32;
    (r << 16) | (g << 8) | bl
}

fn rasterize_air_hockey_rink() -> Vec<u32> {
    let mut bg = Canvas::new(LOGICAL_W, LOGICAL_H);
    bg.clear(0x0007_0D1B);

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

    // Deep cyber-ice surface with subtle vertical sheen bands
    bg.fill_rect(
        rink_ox as i32,
        rink_oy as i32,
        rink_w as i32,
        rink_h as i32,
        0x000B_1326,
        1.0,
    );
    let band_w = 58;
    let mut bx = rink_ox as i32;
    let mut even = false;
    while bx < (rink_ox + rink_w) as i32 {
        if even {
            let bw = band_w.min((rink_ox + rink_w) as i32 - bx);
            bg.fill_rect(bx, rink_oy as i32, bw, rink_h as i32, 0x000E_1830, 0.85);
        }
        even = !even;
        bx += band_w;
    }

    // Half-tinted subtle neon ambient side-rails
    let half_w = (rink_w * 0.5) as i32;
    bg.fill_rect(rink_ox as i32, rink_oy as i32, half_w, 6, 0x0016_4E63, 1.0);
    bg.fill_rect(
        rink_ox as i32,
        (rink_oy + rink_h) as i32 - 6,
        half_w,
        6,
        0x0016_4E63,
        1.0,
    );
    bg.fill_rect(
        rink_ox as i32 + half_w,
        rink_oy as i32,
        half_w,
        6,
        0x006B_1230,
        1.0,
    );
    bg.fill_rect(
        rink_ox as i32 + half_w,
        (rink_oy + rink_h) as i32 - 6,
        half_w,
        6,
        0x006B_1230,
        1.0,
    );
    bg.fill_rect(
        rink_ox as i32,
        rink_oy as i32,
        6,
        rink_h as i32,
        0x0016_4E63,
        1.0,
    );
    bg.fill_rect(
        (rink_ox + rink_w) as i32 - 6,
        rink_oy as i32,
        6,
        rink_h as i32,
        0x006B_1230,
        1.0,
    );

    // Crisp outer frame
    bg.stroke_rect(
        rink_ox as i32 - 2,
        rink_oy as i32 - 2,
        rink_w as i32 + 4,
        rink_h as i32 + 4,
        2,
        0x0033_4155,
    );

    // Centerline & double neon faceoff ring
    let (cx, cy) = to_px(0.0, 0.0);
    bg.fill_rect(
        cx as i32 - 2,
        rink_oy as i32 + 6,
        4,
        rink_h as i32 - 12,
        0x001E_3A5F,
        0.95,
    );
    bg.stroke_circle(cx, cy, 0.16 * scale, 4.0, 0x001E_3A5F, 0.95);
    bg.stroke_circle(cx, cy, 0.045 * scale, 2.0, 0x0038_BDF8, 0.45);

    // 4 faceoff dots
    for (fx, fy, col) in [
        (-0.55, -0.25, 0x0022_D3EE),
        (-0.55, 0.25, 0x0022_D3EE),
        (0.55, -0.25, 0x00F4_3F5E),
        (0.55, 0.25, 0x00F4_3F5E),
    ] {
        let (dx, dy) = to_px(fx, fy);
        bg.stroke_circle(dx, dy, 0.065 * scale, 2.0, col, 0.22);
        bg.fill_circle(dx, dy, 5.0, col, 0.45);
    }

    // Goalie creases
    let (lgx, lgy) = to_px(-RINK_HALF_W, 0.0);
    let (rgx, rgy) = to_px(RINK_HALF_W, 0.0);
    bg.stroke_circle(lgx, lgy, GOAL_HALF_H * 1.18 * scale, 2.5, 0x0022_D3EE, 0.28);
    bg.stroke_circle(rgx, rgy, GOAL_HALF_H * 1.18 * scale, 2.5, 0x00F4_3F5E, 0.28);
    bg.fill_rect(
        0,
        rink_oy as i32 - 20,
        rink_ox as i32 - 2,
        rink_h as i32 + 40,
        0x0007_0D1B,
        1.0,
    );
    bg.fill_rect(
        (rink_ox + rink_w) as i32 + 2,
        rink_oy as i32 - 20,
        LOGICAL_W as i32 - (rink_ox + rink_w) as i32,
        rink_h as i32 + 40,
        0x0007_0D1B,
        1.0,
    );

    // Goal mouths (glowing cyan / magenta pockets) + metallic goal-post caps
    let goal_h_px = (GOAL_HALF_H * 2.0 * scale) as i32;
    let goal_top = (cy - GOAL_HALF_H * scale) as i32;
    bg.fill_rect(
        rink_ox as i32 - 6,
        goal_top,
        12,
        goal_h_px,
        0x0022_D3EE,
        0.95,
    );
    bg.fill_rect(
        (rink_ox + rink_w) as i32 - 6,
        goal_top,
        12,
        goal_h_px,
        0x00F4_3F5E,
        0.95,
    );
    for (px, py, rim) in [
        (-RINK_HALF_W, -GOAL_HALF_H, 0x0022_D3EE),
        (-RINK_HALF_W, GOAL_HALF_H, 0x0022_D3EE),
        (RINK_HALF_W, -GOAL_HALF_H, 0x00F4_3F5E),
        (RINK_HALF_W, GOAL_HALF_H, 0x00F4_3F5E),
    ] {
        let (gx, gy) = to_px(px, py);
        bg.fill_circle(gx, gy, 7.0, 0x00E2_E8F0, 1.0);
        bg.stroke_circle(gx, gy, 7.0, 2.0, rim, 0.95);
    }

    bg.pixels
}

fn blit_shifted(dst: &mut [u32], src: &[u32], w: usize, h: usize, dx: i32, dy: i32, bg_color: u32) {
    if dx == 0 && dy == 0 {
        dst.copy_from_slice(src);
        return;
    }
    for dst_y in 0..h {
        let d_off = dst_y * w;
        let src_y = dst_y as i32 - dy;
        if src_y < 0 || src_y >= h as i32 {
            dst[d_off..d_off + w].fill(bg_color);
            continue;
        }
        let s_off = (src_y as usize) * w;
        if dx >= 0 {
            let shift = (dx as usize).min(w);
            if shift > 0 {
                dst[d_off..d_off + shift].fill(bg_color);
            }
            if shift < w {
                dst[d_off + shift..d_off + w].copy_from_slice(&src[s_off..s_off + (w - shift)]);
            }
        } else {
            let shift = dx.unsigned_abs().min(w as u32) as usize;
            let copy_len = w - shift;
            if copy_len > 0 {
                dst[d_off..d_off + copy_len].copy_from_slice(&src[s_off + shift..s_off + w]);
            }
            if shift > 0 {
                dst[d_off + copy_len..d_off + w].fill(bg_color);
            }
        }
    }
}

fn render_air_hockey(
    canvas: &mut Canvas,
    state: &AirHockeyRenderState,
    cache: &mut TrackSurfaceCache,
) {
    if cache.rink_pixels.len() != canvas.pixels.len() {
        cache.rink_pixels = rasterize_air_hockey_rink();
    }

    // Deterministic micro screen-shake applied uniformly to the cached rink & dynamic entities.
    let rink_w = 1160.0_f32;
    let rink_h = 580.0_f32;
    let shake_amp = state.shake_intensity.clamp(0.0, 1.0) * 7.5;
    let shake_dx = ((state.match_elapsed_secs * 73.0).sin() * shake_amp).round() as i32;
    let shake_dy = ((state.match_elapsed_secs * 97.0).cos() * shake_amp).round() as i32;

    blit_shifted(
        &mut canvas.pixels,
        &cache.rink_pixels,
        LOGICAL_W,
        LOGICAL_H,
        shake_dx,
        shake_dy,
        0x0007_0D1B,
    );

    // Top HUD bar (72px tall, stays rock-solid while rink shakes beneath it)
    canvas.fill_rect(0, 0, LOGICAL_W as i32, 72, 0x000F_172A, 1.0);
    canvas.fill_rect(0, 70, LOGICAL_W as i32, 2, 0x001E_293B, 1.0);

    let left_short: String = state.left_name.chars().take(12).collect();
    canvas.draw_text(&left_short, 36, 22, 3, 0x0022_D3EE);
    let right_short: String = state.right_name.chars().take(12).collect();
    let right_w = (right_short.chars().count() as i32) * 18;
    canvas.draw_text(
        &right_short,
        (LOGICAL_W as i32 - 36 - right_w).max(940),
        22,
        3,
        0x00F4_3F5E,
    );

    let score_str = format!("{}  -  {}", state.score_left, state.score_right);
    let score_col = match state.goal_flash_side {
        Some(Side::Left) => 0x0022_D3EE,
        Some(Side::Right) => 0x00F4_3F5E,
        None => 0x00F8_FAFC,
    };
    canvas.draw_text_centered(&score_str, (LOGICAL_W / 2) as i32, 16, 5, score_col);

    let secs = state.remaining_secs.ceil().max(0.0) as u32;
    let clutch = state.phase == MatchPhase::Playing && state.remaining_secs <= 10.0;
    let clutch_pulse = if clutch {
        0.5 + 0.5 * (state.match_elapsed_secs * 10.0).sin()
    } else {
        0.0
    };
    let timer_col = if clutch {
        blend_rgb(0x00FB_BF24, 0x00EF_4444, clutch_pulse)
    } else {
        0x00FB_BF24
    };
    let timer_str = format!("{:02}:{:02}", secs / 60, secs % 60);
    canvas.draw_text(&timer_str, (LOGICAL_W as i32 / 2) + 170, 22, 3, timer_col);

    let rink_ox = (LOGICAL_W as f32 - rink_w) * 0.5 + shake_dx as f32;
    let rink_oy = 72.0 + ((LOGICAL_H as f32 - 72.0) - rink_h) * 0.5 + shake_dy as f32;
    let scale = rink_w / (2.0 * RINK_HALF_W);

    let to_px = |wx: f32, wy: f32| -> (f32, f32) {
        (
            rink_ox + (wx + RINK_HALF_W) * scale,
            rink_oy + (wy + RINK_HALF_H) * scale,
        )
    };

    // Goal-celebration pulsing neon rink border
    if let Some(side) = state.goal_flash_side {
        let gcol = match side {
            Side::Left => 0x0022_D3EE,
            Side::Right => 0x00F4_3F5E,
        };
        let pulse = (1.0 - state.goal_flash_progress).clamp(0.0, 1.0);
        if pulse > 0.05 {
            let thick = 6 + (pulse * 6.0) as i32;
            canvas.stroke_rect(
                rink_ox as i32,
                rink_oy as i32,
                rink_w as i32,
                rink_h as i32,
                thick,
                gcol,
            );
        }
    } else if clutch && clutch_pulse > 0.35 {
        let col = 0x00EF_4444;
        let ox = rink_ox as i32;
        let oy = rink_oy as i32;
        let rw = rink_w as i32;
        let rh = rink_h as i32;
        canvas.fill_rect(ox, oy, 34, 4, col, clutch_pulse * 0.8);
        canvas.fill_rect(ox + rw - 34, oy, 34, 4, col, clutch_pulse * 0.8);
        canvas.fill_rect(ox, oy + rh - 4, 34, 4, col, clutch_pulse * 0.8);
        canvas.fill_rect(ox + rw - 34, oy + rh - 4, 34, 4, col, clutch_pulse * 0.8);
    }

    // Moving obstacles with white-gold hit-flash & expanding deflection rim
    for obs in &state.obstacles {
        let (ox, oy) = to_px(obs.x, obs.y);
        let r = obs.radius * scale;
        let flash = obs.hit_flash.clamp(0.0, 1.0);
        if flash > 0.04 {
            let halo_col = match obs.shape {
                ObstacleShape::Circle => 0x00E9_D5FF,
                ObstacleShape::Square => 0x00FE_F08A,
                ObstacleShape::Triangle => 0x00A7_F3D0,
            };
            canvas.stroke_circle(
                ox,
                oy,
                r + 4.0 + (1.0 - flash) * 18.0,
                3.5,
                halo_col,
                flash * 0.85,
            );
        }
        match obs.shape {
            ObstacleShape::Circle => {
                let fill = blend_rgb(0x00A8_55F7, 0x00FF_FFFF, flash * 0.75);
                canvas.fill_circle(ox, oy, r, fill, 0.94);
                canvas.stroke_circle(ox, oy, r, 3.0, 0x00E9_D5FF, 0.95);
            }
            ObstacleShape::Square => {
                let fill = blend_rgb(0x00FB_BF24, 0x00FF_FFFF, flash * 0.8);
                canvas.fill_rotated_square(ox, oy, r * 0.88, obs.angle, fill);
            }
            ObstacleShape::Triangle => {
                let fill = blend_rgb(0x0010_B981, 0x00FF_FFFF, flash * 0.8);
                canvas.fill_rotated_triangle(ox, oy, r * 1.12, obs.angle, fill);
            }
        }
    }

    // Impact shockwaves & deterministic radial sparks
    for imp in &state.impacts {
        let u = (imp.age / imp.max_age.max(1e-3)).clamp(0.0, 1.0);
        let fade = (1.0 - u) * (1.0 - u * 0.35);
        let (ix, iy) = to_px(imp.x, imp.y);
        let col = match imp.kind {
            AirHockeyImpactKind::Mallet => match imp.color_side {
                Some(Side::Left) => 0x0022_D3EE,
                Some(Side::Right) => 0x00F4_3F5E,
                None => 0x00F8_FAFC,
            },
            AirHockeyImpactKind::Rail => 0x0038_BDF8,
            AirHockeyImpactKind::GoalPost => 0x00FA_CC15,
            AirHockeyImpactKind::Obstacle => 0x00FE_F08A,
            AirHockeyImpactKind::Goal => match imp.color_side {
                Some(Side::Left) => 0x0022_D3EE,
                Some(Side::Right) => 0x00F4_3F5E,
                None => 0x00FA_CC15,
            },
        };

        let ring_r = match imp.kind {
            AirHockeyImpactKind::Goal => 18.0 + u * 190.0,
            AirHockeyImpactKind::Mallet => 12.0 + u * (54.0 + imp.intensity * 42.0),
            AirHockeyImpactKind::GoalPost => 10.0 + u * 64.0,
            _ => 8.0 + u * (38.0 + imp.intensity * 26.0),
        };
        canvas.stroke_circle(ix, iy, ring_r, 3.0 + (1.0 - u) * 2.5, col, fade * 0.85);
        if (imp.kind == AirHockeyImpactKind::Mallet && imp.intensity > 0.72)
            || imp.kind == AirHockeyImpactKind::Goal
        {
            canvas.stroke_circle(ix, iy, ring_r * 0.62, 2.5, 0x00FF_FFFF, fade * 0.7);
        }

        let spark_count: usize = match imp.kind {
            AirHockeyImpactKind::Goal => 14,
            AirHockeyImpactKind::GoalPost => 9,
            AirHockeyImpactKind::Mallet if imp.intensity > 0.72 => 10,
            _ => 6,
        };
        let base_angle = imp.ny.atan2(imp.nx);
        let spread = if imp.kind == AirHockeyImpactKind::Goal {
            2.3
        } else {
            2.8
        };
        for s_i in 0..spark_count {
            let frac = (s_i as f32 / spark_count.max(1) as f32) - 0.5;
            let jitter = ((imp.x * 31.7 + imp.y * 17.3 + s_i as f32 * 2.1).sin()) * 0.18;
            let ang = base_angle + frac * spread + jitter;
            let speed_px = match imp.kind {
                AirHockeyImpactKind::Goal => 150.0 + (s_i % 3) as f32 * 45.0,
                _ => 42.0 + imp.intensity * 78.0 + (s_i % 3) as f32 * 14.0,
            };
            let dist0 = (u * speed_px).max(4.0);
            let tail = (10.0 + imp.intensity * 14.0) * fade;
            let (sa, ca) = ang.sin_cos();
            let ax = ix + ca * (dist0 - tail).max(0.0);
            let ay = iy + sa * (dist0 - tail).max(0.0);
            let bx = ix + ca * dist0;
            let by = iy + sa * dist0;
            let spark_col = if s_i % 2 == 0 { col } else { 0x00FF_FBEB };
            canvas.draw_line(ax, ay, bx, by, 2.6, spark_col, fade * 0.92);
        }
    }

    // Velocity-reactive puck comet trail & Power-Shot overdrive glow
    let puck_speed = state.puck_vx.hypot(state.puck_vy);
    let overdrive = ((puck_speed - 1.75) / 1.15).clamp(0.0, 1.0);
    let base_trail_col = match state.last_hit_side {
        Some(Side::Left) => 0x0022_D3EE,
        Some(Side::Right) => 0x00F4_3F5E,
        None => 0x0094_A3B8,
    };
    let trail_col = if overdrive > 0.05 {
        blend_rgb(base_trail_col, 0x00F9_7316, overdrive)
    } else {
        base_trail_col
    };
    let pr = PUCK_RADIUS * scale;
    let trail_len = state.puck_trail.len();
    for (idx, &(tx, ty)) in state.puck_trail.iter().enumerate() {
        let t = (idx + 1) as f32 / (trail_len + 1) as f32;
        let (px, py) = to_px(tx, ty);
        let r = pr * (0.30 + t * 0.62);
        let a = t * t * (0.36 + overdrive * 0.28);
        canvas.fill_circle(px, py, r, trail_col, a);
    }

    // Left & Right mallets with lightsaber motion streaks & plasma aura
    let mr = MALLET_RADIUS * scale;
    for (mx, my, mvx, mvy, speed, outer_col, core_col, glow_col) in [
        (
            state.left_x,
            state.left_y,
            state.left_vx,
            state.left_vy,
            state.left_speed,
            0x0006_B6D4_u32,
            0x00EC_FEFF_u32,
            0x0022_D3EE_u32,
        ),
        (
            state.right_x,
            state.right_y,
            state.right_vx,
            state.right_vy,
            state.right_speed,
            0x00E1_1D48_u32,
            0x00FF_F1F2_u32,
            0x00F4_3F5E_u32,
        ),
    ] {
        let (px, py) = to_px(mx, my);
        let glow = (speed / 2.8).clamp(0.0, 1.0);
        if speed > 0.45 {
            let nx = mvx / speed;
            let ny = mvy / speed;
            for step in 1..=3 {
                let d = step as f32 * (6.0 + glow * 10.0);
                let a = (0.28 - step as f32 * 0.07) * glow;
                canvas.fill_circle(
                    px - nx * d,
                    py - ny * d,
                    mr * (1.0 - step as f32 * 0.12),
                    glow_col,
                    a,
                );
            }
        }
        if glow > 0.05 {
            canvas.stroke_circle(
                px,
                py,
                mr + 5.0 + glow * 9.0,
                4.0,
                glow_col,
                0.35 + glow * 0.50,
            );
        }
        canvas.fill_circle(px, py, mr, outer_col, 1.0);
        canvas.stroke_circle(px, py, mr * 0.78, 2.0, glow_col, 0.85);
        canvas.fill_circle(px, py, mr * 0.46, core_col, 0.94);
    }

    // Metallic / overdrive plasma puck
    let (px, py) = to_px(state.puck_x, state.puck_y);
    if overdrive > 0.12 {
        canvas.stroke_circle(
            px,
            py,
            pr + 4.0 + overdrive * 7.0,
            3.5,
            blend_rgb(0x00FB_BF24, 0x00F9_7316, overdrive),
            0.45 + overdrive * 0.45,
        );
    }
    let puck_body = blend_rgb(0x00CB_D5E1, 0x00FE_F08A, overdrive * 0.75);
    let puck_rim = blend_rgb(0x00F8_FAFC, 0x00FB_923C, overdrive * 0.7);
    canvas.fill_circle(px, py, pr, puck_body, 1.0);
    canvas.stroke_circle(px, py, pr * 0.72, 3.0, puck_rim, 0.95);

    // Goal celebration banner during GoalPause
    if state.phase == MatchPhase::GoalPause {
        if let Some(scorer) = state.goal_flash_side {
            let (name, col) = match scorer {
                Side::Left => (state.left_name.as_str(), 0x0022_D3EE),
                Side::Right => (state.right_name.as_str(), 0x00F4_3F5E),
            };
            let bw = 460;
            let bh = 112;
            let bx = (LOGICAL_W as i32 - bw) / 2;
            let by = (LOGICAL_H as i32 - bh) / 2;
            canvas.fill_rect(bx, by, bw, bh, 0x0007_0D1B, 0.90);
            canvas.stroke_rect(bx, by, bw, bh, 4, col);
            canvas.draw_text_centered("GOAL!", (LOGICAL_W / 2) as i32, by + 18, 5, col);
            canvas.draw_text_centered(
                &name.chars().take(14).collect::<String>(),
                (LOGICAL_W / 2) as i32,
                by + 74,
                3,
                0x00F8_FAFC,
            );
        }
    }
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

fn draw_battleship_hull(
    canvas: &mut Canvas,
    origin: (i32, i32),
    cell: i32,
    ship: PlacedShip,
    fill_rgb: u32,
    rim_rgb: u32,
    alpha: f32,
) {
    let (gx, gy) = origin;
    let cf = cell as f32;
    let ax = gx as f32 + (ship.col as f32 + 0.5) * cf;
    let ay = gy as f32 + (ship.row as f32 + 0.5) * cf;
    let (bx, by) = match ship.orientation {
        ShipOrientation::Horizontal => (
            gx as f32 + ((ship.col + ship.length - 1) as f32 + 0.5) * cf,
            ay,
        ),
        ShipOrientation::Vertical => (
            ax,
            gy as f32 + ((ship.row + ship.length - 1) as f32 + 0.5) * cf,
        ),
    };
    let radius = cf * 0.34;
    canvas.fill_capsule(ax, ay, bx, by, radius + 2.5, rim_rgb, alpha);
    canvas.fill_capsule(ax, ay, bx, by, radius, fill_rgb, alpha);
}

fn render_battleship(canvas: &mut Canvas, state: &BattleshipRenderState) {
    canvas.clear(0x0007_1326);

    // Top HUD bar (72px tall)
    canvas.fill_rect(0, 0, LOGICAL_W as i32, 72, 0x000F_172A, 1.0);
    canvas.fill_rect(0, 70, LOGICAL_W as i32, 2, 0x001E_293B, 1.0);

    let p0 = &state.players[0];
    let p1 = &state.players[1];

    // Left player header (Cyan)
    let p0_short: String = p0.name.chars().take(12).collect();
    canvas.draw_text(&p0_short, 28, 12, 3, 0x0022_D3EE);
    canvas.draw_text(
        &format!("SHIPS: {}/{}", p0.ships_remaining, p0.ships_total),
        28,
        44,
        2,
        0x0094_A3B8,
    );

    // Right player header (Coral/Rose)
    let p1_short: String = p1.name.chars().take(12).collect();
    let p1_w = (p1_short.chars().count() as i32) * 18;
    canvas.draw_text(
        &p1_short,
        (LOGICAL_W as i32 - 28 - p1_w).max(900),
        12,
        3,
        0x00F4_3F5E,
    );
    let p1_sub = format!("SHIPS: {}/{}", p1.ships_remaining, p1.ships_total);
    let p1_sub_w = (p1_sub.chars().count() as i32) * 12;
    canvas.draw_text(
        &p1_sub,
        (LOGICAL_W as i32 - 28 - p1_sub_w).max(900),
        44,
        2,
        0x0094_A3B8,
    );

    // Center banner
    let banner_col = match state.phase {
        BattleshipPhase::Finished => 0x0022_C55E,
        BattleshipPhase::ShotResolve => 0x00FB_923C,
        BattleshipPhase::ReadyBanner => 0x0038_BDF8,
        _ => 0x00FB_BF24,
    };
    canvas.draw_text_centered(
        &state.status_banner,
        (LOGICAL_W / 2) as i32,
        14,
        3,
        banner_col,
    );
    let sub_banner = match state.phase {
        BattleshipPhase::Placement => {
            if state.vs_ai {
                "1P VS ADMIRAL BOT".to_string()
            } else {
                "PRIVATE PHONE DEPLOYMENT".to_string()
            }
        }
        BattleshipPhase::Finished => "REVEALING SURVIVING FLEETS".to_string(),
        _ => format!("TURN {}", state.turn_number.max(1)),
    };
    canvas.draw_text_centered(&sub_banner, (LOGICAL_W / 2) as i32, 46, 2, 0x0094_A3B8);

    // Side-by-side 10x10 ocean grids
    let grid_n = state.grid_size.max(1) as i32;
    let cell = 44;
    let gw = grid_n * cell; // 440
    let gh = grid_n * cell; // 440
    let gy = 122;
    let gx_for = [86_i32, 754_i32];
    let accent_for = [0x0022_D3EE_u32, 0x00F4_3F5E_u32];
    let target_seat = (1 - state.active_seat) as usize;

    for seat in 0..2 {
        let gx = gx_for[seat];
        let p = &state.players[seat];
        let is_under_attack = matches!(
            state.phase,
            BattleshipPhase::Battle | BattleshipPhase::ShotResolve
        ) && seat == target_seat;

        // Board label
        let title = format!("{}'S WATERS", p.name.chars().take(12).collect::<String>());
        canvas.draw_text_centered(&title, gx + gw / 2, 78, 2, accent_for[seat]);

        // Column headers A..J
        for c in 0..grid_n {
            let letter = ((b'A' + c as u8) as char).to_string();
            canvas.draw_text_centered(&letter, gx + c * cell + cell / 2, 100, 2, 0x0064_748B);
        }
        // Row headers 1..10
        for r in 0..grid_n {
            let num = format!("{}", r + 1);
            let nx = if r == 9 { gx - 30 } else { gx - 20 };
            canvas.draw_text(&num, nx, gy + r * cell + 14, 2, 0x0064_748B);
        }

        // Outer glowing frame if this board is the current target
        if is_under_attack {
            let attacker_col = accent_for[1 - seat];
            canvas.stroke_rect(gx - 5, gy - 5, gw + 10, gh + 10, 4, attacker_col);
        } else {
            canvas.stroke_rect(gx - 3, gy - 3, gw + 6, gh + 6, 3, 0x001E_3A5F);
        }

        // Ocean cells
        for r in 0..grid_n {
            for c in 0..grid_n {
                let cx0 = gx + c * cell;
                let cy0 = gy + r * cell;
                let bg = if (r + c) % 2 == 0 {
                    0x000B_203A
                } else {
                    0x000E_2645
                };
                canvas.fill_rect(cx0, cy0, cell - 1, cell - 1, bg, 1.0);
            }
        }

        // Reveal surviving hidden ships ONLY when Finished
        if state.phase == BattleshipPhase::Finished {
            for &ship in &p.revealed_ships {
                if !ship.sunk {
                    draw_battleship_hull(
                        canvas,
                        (gx, gy),
                        cell,
                        ship,
                        0x000F_766E,
                        0x005E_EAD4,
                        0.88,
                    );
                }
            }
        }

        // Draw sunk ships as steel-dark hulls underneath hit markers
        for &ship in &p.sunk_ships {
            draw_battleship_hull(canvas, (gx, gy), cell, ship, 0x0033_4155, 0x00EF_4444, 0.95);
        }

        // Cell markers (Miss, Cleared, Hit, Sunk flame)
        for r in 0..grid_n {
            for c in 0..grid_n {
                let idx = (r * grid_n + c) as usize;
                let cell_state = p.cells.get(idx).copied().unwrap_or(PublicCell::Unknown);
                let mx = gx as f32 + (c as f32 + 0.5) * cell as f32;
                let my = gy as f32 + (r as f32 + 0.5) * cell as f32;

                match cell_state {
                    PublicCell::Unknown => {}
                    PublicCell::Cleared => {
                        canvas.fill_circle(mx, my, 3.5, 0x0047_5569, 0.85);
                    }
                    PublicCell::Miss => {
                        canvas.stroke_circle(mx, my, 12.0, 2.8, 0x007D_D3FC, 0.92);
                        canvas.fill_circle(mx, my, 3.5, 0x00E0_F2FE, 0.95);
                    }
                    PublicCell::Hit => {
                        canvas.fill_circle(mx, my, 15.0, 0x00EA_580C, 0.35);
                        canvas.draw_line(
                            mx - 10.0,
                            my - 10.0,
                            mx + 10.0,
                            my + 10.0,
                            4.0,
                            0x00F9_7316,
                            1.0,
                        );
                        canvas.draw_line(
                            mx + 10.0,
                            my - 10.0,
                            mx - 10.0,
                            my + 10.0,
                            4.0,
                            0x00F9_7316,
                            1.0,
                        );
                        canvas.fill_circle(mx, my, 4.5, 0x00FE_F08A, 1.0);
                    }
                    PublicCell::Sunk => {
                        canvas.draw_line(
                            mx - 8.0,
                            my - 8.0,
                            mx + 8.0,
                            my + 8.0,
                            3.2,
                            0x00EF_4444,
                            1.0,
                        );
                        canvas.draw_line(
                            mx + 8.0,
                            my - 8.0,
                            mx - 8.0,
                            my + 8.0,
                            3.2,
                            0x00EF_4444,
                            1.0,
                        );
                    }
                }
            }
        }

        // Placement overlay card (never reveals any ship locations)
        if state.phase == BattleshipPhase::Placement {
            let cx = gx as f32 + gw as f32 * 0.5;
            let cy = gy as f32 + gh as f32 * 0.5;
            // Subtle rotating sonar sweep
            let sweep_angle = state.phase_elapsed_secs * 1.8 + (seat as f32 * 1.4);
            let (s, c) = sweep_angle.sin_cos();
            canvas.stroke_circle(cx, cy, 130.0, 2.0, 0x001E_3A5F, 0.75);
            canvas.stroke_circle(cx, cy, 70.0, 2.0, 0x001E_3A5F, 0.75);
            canvas.draw_line(
                cx,
                cy,
                cx + c * 145.0,
                cy + s * 145.0,
                3.0,
                0x0038_BDF8,
                0.55,
            );

            let card_w = 300;
            let card_h = 96;
            let bx = gx + (gw - card_w) / 2;
            let by = gy + (gh - card_h) / 2;
            canvas.fill_rect(bx, by, card_w, card_h, 0x0009_0D16, 0.90);
            let border = if p.ready { 0x0022_C55E } else { 0x00FB_BF24 };
            canvas.stroke_rect(bx, by, card_w, card_h, 3, border);
            let status = if p.ready {
                "FLEET READY!"
            } else {
                "DEPLOYING..."
            };
            canvas.draw_text_centered(status, gx + gw / 2, by + 20, 3, border);
            let sub = format!("{}/{} SHIPS PLACED", p.ships_placed, p.ships_total);
            canvas.draw_text_centered(&sub, gx + gw / 2, by + 58, 2, 0x00CB_D5E1);
        }

        // Live aiming crosshair on target board during Battle
        if state.phase == BattleshipPhase::Battle && seat == target_seat {
            if let Some((ac, ar)) = state.aim_cell {
                let ax0 = gx + (ac as i32) * cell;
                let ay0 = gy + (ar as i32) * cell;
                let mx = ax0 as f32 + cell as f32 * 0.5;
                let my = ay0 as f32 + cell as f32 * 0.5;
                let pulse = 0.65 + 0.35 * (state.phase_elapsed_secs * 6.0).sin().abs();
                canvas.fill_rect(
                    ax0 + 2,
                    ay0 + 2,
                    cell - 5,
                    cell - 5,
                    0x00FA_CC15,
                    0.16 * pulse,
                );
                canvas.stroke_rect(ax0 + 2, ay0 + 2, cell - 5, cell - 5, 3, 0x00FA_CC15);
                canvas.stroke_circle(mx, my, 13.0, 2.5, 0x00FA_CC15, pulse);
            }
        }

        // Fleet status bar below each grid (y = 582..690)
        let mut fx = gx;
        let mut fy = 584;
        let seg_w = 14;
        let seg_h = 16;
        for &(len, sunk) in &p.fleet_status {
            let ship_w = (len as i32) * seg_w + 6;
            if fx + ship_w > gx + gw {
                fx = gx;
                fy += 30;
            }
            let (fill, rim) = if sunk {
                (0x001E_293B, 0x00EF_4444)
            } else {
                (0x0016_324F, accent_for[seat])
            };
            canvas.fill_rect(fx, fy, ship_w, seg_h + 6, fill, 1.0);
            canvas.stroke_rect(fx, fy, ship_w, seg_h + 6, 2, rim);
            for s_i in 0..(len as i32) {
                let bx = fx + 4 + s_i * seg_w;
                let dot_col = if sunk { 0x007F_1D1D } else { accent_for[seat] };
                canvas.fill_rect(bx, fy + 4, seg_w - 4, seg_h - 2, dot_col, 0.9);
            }
            if sunk {
                canvas.draw_line(
                    fx as f32 + 2.0,
                    fy as f32 + 2.0,
                    (fx + ship_w - 2) as f32,
                    (fy + seg_h + 4) as f32,
                    2.5,
                    0x00EF_4444,
                    0.95,
                );
            }
            fx += ship_w + 10;
        }
    }

    // Center tactical column (x = 540..740)
    let mid_x = (LOGICAL_W / 2) as i32;
    if matches!(
        state.phase,
        BattleshipPhase::Battle | BattleshipPhase::ShotResolve
    ) {
        let atk_col = accent_for[state.active_seat as usize];
        let arrow = if state.active_seat == 0 {
            "ATTACK >>>"
        } else {
            "<<< ATTACK"
        };
        canvas.draw_text_centered(arrow, mid_x, 260, 2, atk_col);
        let turn_name: String = state.players[state.active_seat as usize]
            .name
            .chars()
            .take(10)
            .collect();
        canvas.draw_text_centered(&turn_name, mid_x, 294, 2, 0x00F8_FAFC);
    } else if state.phase == BattleshipPhase::ReadyBanner {
        canvas.draw_text_centered("ENGAGE!", mid_x, 280, 3, 0x0038_BDF8);
    }

    // Rules badges in center column
    let mut badge_y = 370;
    if state.no_touching {
        canvas.fill_rect(mid_x - 74, badge_y, 148, 28, 0x0013_1C31, 1.0);
        canvas.stroke_rect(mid_x - 74, badge_y, 148, 28, 2, 0x0033_4155);
        canvas.draw_text_centered("NO TOUCH", mid_x, badge_y + 7, 2, 0x0094_A3B8);
        badge_y += 38;
    }
    if state.bonus_shot {
        canvas.fill_rect(mid_x - 74, badge_y, 148, 28, 0x0013_1C31, 1.0);
        canvas.stroke_rect(mid_x - 74, badge_y, 148, 28, 2, 0x0033_4155);
        canvas.draw_text_centered("BONUS HIT", mid_x, badge_y + 7, 2, 0x00FB_BF24);
    }

    // Accuracy / shot stats
    canvas.draw_text_centered("SHOTS / HITS", mid_x, 476, 2, 0x0064_748B);
    canvas.draw_text_centered(
        &format!("P1: {}/{}", p0.shots_fired, p0.hits_landed),
        mid_x,
        504,
        2,
        0x0022_D3EE,
    );
    canvas.draw_text_centered(
        &format!("P2: {}/{}", p1.shots_fired, p1.hits_landed),
        mid_x,
        530,
        2,
        0x00F4_3F5E,
    );

    // Animated cannon shell flight + splash/explosion during ShotResolve
    if state.phase == BattleshipPhase::ShotResolve {
        if let Some(ev) = &state.last_shot {
            let sx = gx_for[ev.shooter_seat as usize] as f32 + gw as f32 * 0.5;
            let sy = gy as f32 + gh as f32 * 0.5;
            let tx = gx_for[ev.target_seat as usize] as f32 + (ev.col as f32 + 0.5) * cell as f32;
            let ty = gy as f32 + (ev.row as f32 + 0.5) * cell as f32;
            let impact_t = 0.40_f32;

            if ev.anim_progress < impact_t {
                let u = (ev.anim_progress / impact_t).clamp(0.0, 1.0);
                let px = sx + (tx - sx) * u;
                let py = sy + (ty - sy) * u - 115.0 * 4.0 * u * (1.0 - u);

                let tail_u = (u - 0.14).max(0.0);
                let qx = sx + (tx - sx) * tail_u;
                let qy = sy + (ty - sy) * tail_u - 115.0 * 4.0 * tail_u * (1.0 - tail_u);

                canvas.draw_line(qx, qy, px, py, 6.0, 0x00FB_923C, 0.75);
                canvas.fill_circle(px, py, 7.5, 0x00FE_F08A, 1.0);
                canvas.stroke_circle(tx, ty, 16.0 * (1.0 - u * 0.4), 2.5, 0x00FA_CC15, 0.75);
            } else {
                let v = ((ev.anim_progress - impact_t) / (1.0 - impact_t)).clamp(0.0, 1.0);
                let fade = 1.0 - v;
                match ev.outcome {
                    ShotOutcome::Miss => {
                        canvas.stroke_circle(tx, ty, 8.0 + v * 34.0, 4.0, 0x007D_D3FC, fade);
                        canvas.fill_circle(tx, ty, 12.0 * fade, 0x00E0_F2FE, fade * 0.8);
                    }
                    ShotOutcome::Hit => {
                        canvas.stroke_circle(tx, ty, 10.0 + v * 38.0, 5.0, 0x00F9_7316, fade);
                        canvas.fill_circle(tx, ty, 20.0 * fade, 0x00FE_F08A, fade * 0.9);
                    }
                    ShotOutcome::Sunk { .. } => {
                        canvas.stroke_circle(tx, ty, 14.0 + v * 58.0, 6.0, 0x00EF_4444, fade);
                        canvas.stroke_circle(tx, ty, 8.0 + v * 36.0, 4.0, 0x00FB_BF24, fade);
                        canvas.fill_circle(tx, ty, 28.0 * fade, 0x00FE_F08A, fade * 0.95);
                    }
                }
            }
        }
    }

    // Victory overlay banner during Finished reveal
    if state.phase == BattleshipPhase::Finished {
        let bw = 540;
        let bh = 90;
        let bx = (LOGICAL_W as i32 - bw) / 2;
        let by = 602;
        canvas.fill_rect(bx, by, bw, bh, 0x0009_0D16, 0.92);
        canvas.stroke_rect(bx, by, bw, bh, 3, 0x0022_C55E);
        canvas.draw_text_centered(&state.status_banner, mid_x, by + 18, 4, 0x00FB_BF24);
        canvas.draw_text_centered("ALL ENEMY SHIPS SUNK!", mid_x, by + 58, 2, 0x0022_C55E);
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
        "ANY PLAYER CAN RETURN TO LOBBY",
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
                    if let Err(err) = backend.present_xrgb8888(
                        LOGICAL_W,
                        LOGICAL_H,
                        &canvas.pixels,
                        snapshot.curr.calibration,
                    ) {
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
                calibration: DisplayCalibration::default(),
                calibrating: false,
            },
            updated_at: Instant::now(),
            sim_dt_secs: 1.0 / 120.0,
        };

        let mut canvas = Canvas::new(LOGICAL_W, LOGICAL_H);
        let mut backend = HeadlessBackend::new();
        render_scene(&mut canvas, &scene, 0.5);
        backend
            .present_xrgb8888(LOGICAL_W, LOGICAL_H, &canvas.pixels, scene.curr.calibration)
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
                calibration: DisplayCalibration::default(),
                calibrating: false,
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

    #[test]
    fn tv_renderer_renders_battleship_placement_battle_and_reveal_headless() {
        let mut game = crate::games::battleship::BattleshipGame::with_seed(11);
        let slots = vec![PlayerSlot {
            id: PlayerId(1),
            name: "Dietmar".into(),
            seat: 0,
            car_color: protocol::CarColor::Cyan,
        }];
        game.start(&slots, &GameRegistry::default_options(GameId::Battleship))
            .unwrap();

        let lobby = LobbyState::with_tokens("HOSTTEST", "JOINTEST");
        let mut scene = TvSceneBuffer {
            prev_game: None,
            curr: TvViewSnapshot {
                engine_running: true,
                lobby: lobby.snapshot(),
                qr_url: None,
                qr_caption: None,
                game: Some(game.render_snapshot()),
                outcome: None,
                calibration: DisplayCalibration::default(),
                calibrating: false,
            },
            updated_at: Instant::now(),
            sim_dt_secs: 1.0 / 120.0,
        };
        scene.curr.lobby.phase = LobbyPhase::Playing;

        let mut canvas = Canvas::new(LOGICAL_W, LOGICAL_H);
        render_scene(&mut canvas, &scene, 0.5);
        assert!(
            canvas.pixels.contains(&0x000B_203A),
            "expected ocean tile pixels in Battleship placement frame"
        );

        // Auto-place, ready up, advance into Battle, aim, and render
        game.handle_input(
            PlayerId(1),
            protocol::GameInput::Battleship(protocol::BattleshipInput::AutoPlace),
        );
        game.handle_input(
            PlayerId(1),
            protocol::GameInput::Battleship(protocol::BattleshipInput::ConfirmReady),
        );
        game.tick(2.0);
        game.handle_input(
            PlayerId(1),
            protocol::GameInput::Battleship(protocol::BattleshipInput::AimCell { col: 3, row: 4 }),
        );
        scene.curr.game = Some(game.render_snapshot());
        render_scene(&mut canvas, &scene, 0.5);
        assert!(
            canvas.pixels.contains(&0x00FA_CC15),
            "expected aiming reticle yellow pixels in Battleship battle frame"
        );
    }

    #[test]
    fn tv_calibration_screen_and_viewport_math() {
        let cal = DisplayCalibration {
            left_tenths: 50,
            right_tenths: 50,
            top_tenths: 25,
            bottom_tenths: 25,
        };
        let (ml, mt, iw, ih) = compute_calibrated_viewport(1920, 1080, cal);
        assert_eq!(ml, 96);
        assert_eq!(mt, 27);
        assert_eq!(iw, 1920 - 192);
        assert_eq!(ih, 1080 - 54);

        let lobby = LobbyState::with_calibration(cal);
        let scene = TvSceneBuffer {
            prev_game: None,
            curr: TvViewSnapshot {
                engine_running: true,
                lobby: lobby.snapshot(),
                qr_url: None,
                qr_caption: None,
                game: None,
                outcome: None,
                calibration: cal,
                calibrating: true,
            },
            updated_at: Instant::now(),
            sim_dt_secs: 1.0 / 120.0,
        };
        let mut canvas = Canvas::new(LOGICAL_W, LOGICAL_H);
        render_scene(&mut canvas, &scene, 1.0);
        assert_eq!(canvas.pixels[0], 0x0022_D3EE);
        assert!(canvas.pixels.contains(&0x00FA_CC15));
    }

    #[test]
    fn air_hockey_screen_shake_shifts_cached_rink_in_lockstep_and_keeps_hud_fixed() {
        let mut game = AirHockeyGame::new();
        let players = vec![
            PlayerSlot {
                id: PlayerId(1),
                name: "Left".into(),
                seat: 0,
                car_color: protocol::CarColor::Cyan,
            },
            PlayerSlot {
                id: PlayerId(2),
                name: "Right".into(),
                seat: 1,
                car_color: protocol::CarColor::Red,
            },
        ];
        game.start(&players, &GameRegistry::default_options(GameId::AirHockey))
            .unwrap();
        let GameRenderSnapshot::AirHockey(mut state) = game.render_snapshot() else {
            panic!("expected AirHockey snapshot");
        };
        state.shake_intensity = 0.0;
        let mut canvas_still = Canvas::new(LOGICAL_W, LOGICAL_H);
        let mut cache = TrackSurfaceCache::default();
        render_air_hockey(&mut canvas_still, &state, &mut cache);

        // Pick elapsed time where sin(t * 73) ~ +1.0 -> shake_dx > 0
        state.shake_intensity = 1.0;
        state.match_elapsed_secs = std::f32::consts::FRAC_PI_2 / 73.0;
        let mut canvas_shaken = Canvas::new(LOGICAL_W, LOGICAL_H);
        render_air_hockey(&mut canvas_shaken, &state, &mut cache);

        // Top HUD bar remains identical pixel-for-pixel
        assert_eq!(
            &canvas_still.pixels[..72 * LOGICAL_W],
            &canvas_shaken.pixels[..72 * LOGICAL_W]
        );
        // Rink top-left corner shifts right so original outer rail pixel is now background
        let rink_row = 106;
        assert_ne!(
            canvas_still.pixels[rink_row * LOGICAL_W + 60],
            canvas_shaken.pixels[rink_row * LOGICAL_W + 60]
        );
    }
}
