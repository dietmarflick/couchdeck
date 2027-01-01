use qrcode::{Color, QrCode};

/// Pure-Rust `XRGB8888` (`0x00RRGGBB`) 2D software rasterizer targeting 1280x720
/// at 60 FPS on Raspberry Pi 3+ with zero external GPU/X11 dependencies.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width * height],
        }
    }

    pub fn clear(&mut self, rgb: u32) {
        self.pixels.fill(rgb & 0x00FF_FFFF);
    }

    #[inline]
    pub fn blend_pixel(&mut self, x: i32, y: i32, rgb: u32, alpha: f32) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = (y as usize) * self.width + (x as usize);
        if a >= 0.999 {
            self.pixels[idx] = rgb & 0x00FF_FFFF;
            return;
        }
        let dst = self.pixels[idx];
        let sr = ((rgb >> 16) & 0xFF) as f32;
        let sg = ((rgb >> 8) & 0xFF) as f32;
        let sb = (rgb & 0xFF) as f32;

        let dr = ((dst >> 16) & 0xFF) as f32;
        let dg = ((dst >> 8) & 0xFF) as f32;
        let db = (dst & 0xFF) as f32;

        let inv = 1.0 - a;
        let r = (sr * a + dr * inv) as u32;
        let g = (sg * a + dg * inv) as u32;
        let b = (sb * a + db * inv) as u32;
        self.pixels[idx] = (r << 16) | (g << 8) | b;
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32, alpha: f32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend_pixel(px, py, rgb, alpha);
            }
        }
    }

    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, thick: i32, rgb: u32) {
        self.fill_rect(x, y, w, thick, rgb, 1.0);
        self.fill_rect(x, y + h - thick, w, thick, rgb, 1.0);
        self.fill_rect(x, y, thick, h, rgb, 1.0);
        self.fill_rect(x + w - thick, y, thick, h, rgb, 1.0);
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, rgb: u32, alpha: f32) {
        let x0 = (cx - radius - 1.5).floor().max(0.0) as i32;
        let y0 = (cy - radius - 1.5).floor().max(0.0) as i32;
        let x1 = (cx + radius + 1.5).ceil().min(self.width as f32) as i32;
        let y1 = (cy + radius + 1.5).ceil().min(self.height as f32) as i32;

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        width: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let half_w = width * 0.5;
        let outer = radius + half_w + 1.5;
        let x0 = (cx - outer).floor().max(0.0) as i32;
        let y0 = (cy - outer).floor().max(0.0) as i32;
        let x1 = (cx + outer).ceil().min(self.width as f32) as i32;
        let y1 = (cy + outer).ceil().min(self.height as f32) as i32;

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let edge = (dist - radius).abs();
                let cov = (half_w + 0.5 - edge).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    pub fn fill_rotated_square(&mut self, cx: f32, cy: f32, half: f32, angle: f32, rgb: u32) {
        self.fill_rotated_rect(cx, cy, half, half, angle, rgb, 1.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_rotated_rect(
        &mut self,
        cx: f32,
        cy: f32,
        half_len: f32,
        half_wid: f32,
        angle: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let bound = (half_len * half_len + half_wid * half_wid).sqrt() + 2.0;
        let x0 = (cx - bound).floor().max(0.0) as i32;
        let y0 = (cy - bound).floor().max(0.0) as i32;
        let x1 = (cx + bound).ceil().min(self.width as f32) as i32;
        let y1 = (cy + bound).ceil().min(self.height as f32) as i32;
        let (s, c) = (-angle).sin_cos();

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let lx = dx * c - dy * s;
                let ly = dx * s + dy * c;
                let d = (lx.abs() - half_len).max(ly.abs() - half_wid);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    /// Draws an anti-aliased capsule (thick line segment with rounded endcaps).
    #[allow(clippy::too_many_arguments)]
    pub fn fill_capsule(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        radius: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let min_x = (ax.min(bx) - radius - 1.5).floor().max(0.0) as i32;
        let min_y = (ay.min(by) - radius - 1.5).floor().max(0.0) as i32;
        let max_x = (ax.max(bx) + radius + 1.5).ceil().min(self.width as f32) as i32;
        let max_y = (ay.max(by) + radius + 1.5).ceil().min(self.height as f32) as i32;

        let abx = bx - ax;
        let aby = by - ay;
        let ab_len_sq = abx * abx + aby * aby;

        for py in min_y..max_y {
            let y = py as f32 + 0.5;
            for px in min_x..max_x {
                let x = px as f32 + 0.5;
                let t = if ab_len_sq > 1e-6 {
                    (((x - ax) * abx + (y - ay) * aby) / ab_len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = ax + abx * t;
                let cy = ay + aby * t;
                let dist = ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt();
                let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, rgb, cov * alpha);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_line(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        width: f32,
        rgb: u32,
        alpha: f32,
    ) {
        self.fill_capsule(ax, ay, bx, by, (width * 0.5).max(0.5), rgb, alpha);
    }

    pub fn fill_rotated_triangle(&mut self, cx: f32, cy: f32, radius: f32, angle: f32, rgb: u32) {
        let bound = radius + 2.0;
        let x0 = (cx - bound).floor().max(0.0) as i32;
        let y0 = (cy - bound).floor().max(0.0) as i32;
        let x1 = (cx + bound).ceil().min(self.width as f32) as i32;
        let y1 = (cy + bound).ceil().min(self.height as f32) as i32;
        let (s, c) = (-angle).sin_cos();

        let v0 = (radius, 0.0_f32);
        let v1 = (-0.5 * radius, 0.866_025_4 * radius);
        let v2 = (-0.5 * radius, -0.866_025_4 * radius);

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let lx = dx * c - dy * s;
                let ly = dx * s + dy * c;
                let e0 = edge_signed(lx, ly, v0, v1);
                let e1 = edge_signed(lx, ly, v1, v2);
                let e2 = edge_signed(lx, ly, v2, v0);
                if e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0 {
                    self.blend_pixel(px, py, rgb, 1.0);
                }
            }
        }
    }

    /// Draws a crisp high-contrast QR code card centered at `(cx, cy)`.
    pub fn draw_qr(&mut self, payload: &str, cx: i32, cy: i32, target_size: i32) {
        let Ok(code) = QrCode::new(payload.as_bytes()) else {
            return;
        };
        let modules = code.width() as i32;
        let quiet = 4;
        let total_mods = modules + quiet * 2;
        let scale = (target_size / total_mods).max(2);
        let card_size = total_mods * scale;
        let ox = cx - card_size / 2;
        let oy = cy - card_size / 2;

        self.fill_rect(ox, oy, card_size, card_size, 0x00F8_FAFC, 1.0);

        for my in 0..modules {
            for mx in 0..modules {
                if code[(mx as usize, my as usize)] == Color::Dark {
                    let px = ox + (mx + quiet) * scale;
                    let py = oy + (my + quiet) * scale;
                    self.fill_rect(px, py, scale, scale, 0x0009_0D16, 1.0);
                }
            }
        }
    }

    /// Draws crisp uppercase/ASCII bitmap text using an embedded 5x7 font.
    pub fn draw_text(&mut self, text: &str, x: i32, y: i32, scale: i32, rgb: u32) {
        let mut cursor_x = x;
        for ch in text.chars() {
            let glyph = glyph_5x7(ch.to_ascii_uppercase());
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if (bits >> (4 - col)) & 1 == 1 {
                        self.fill_rect(
                            cursor_x + col * scale,
                            y + (row as i32) * scale,
                            scale,
                            scale,
                            rgb,
                            1.0,
                        );
                    }
                }
            }
            cursor_x += 6 * scale;
        }
    }

    pub fn draw_text_centered(&mut self, text: &str, cx: i32, y: i32, scale: i32, rgb: u32) {
        let width = (text.chars().count() as i32) * 6 * scale - scale;
        self.draw_text(text, cx - width / 2, y, scale, rgb);
    }
}

fn edge_signed(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    (b.0 - a.0) * (py - a.1) - (b.1 - a.1) * (px - a.0)
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '?' => [0x0E, 0x11, 0x02, 0x04, 0x04, 0x00, 0x04],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        _ => [0x00; 7],
    }
}
