//! Pure-Rust RGBA key renderer and pixel transform helpers.
//!
//! Composites a [`KeyVisual`] and live [`PlaybackState`] into an RGBA8 buffer at
//! the target key dimensions. Encoding to BMP/JPEG is left to the hardware
//! upload layer; [`KeyRenderer::render_for_device`] applies the descriptor's
//! upload rotation so the buffer is ready for encoding.

use crate::device::{DeviceDescriptor, ImageRotation};
use deckpad_core::deck::{DeckDeviceKind, KeyVisual};

pub const DEFAULT_BACKGROUND: [u8; 4] = [30, 41, 59, 255];
pub const DEFAULT_TEXT_COLOR: [u8; 4] = [248, 250, 252, 255];
pub const ACTIVE_HIGHLIGHT_COLOR: [u8; 4] = [34, 197, 94, 255];
pub const MUTE_BADGE_COLOR: [u8; 4] = [220, 38, 38, 255];
pub const PROGRESS_TRACK_COLOR: [u8; 4] = [51, 65, 85, 255];
pub const PROGRESS_FILL_COLOR: [u8; 4] = [56, 189, 248, 255];
pub const BADGE_TEXT_COLOR: [u8; 4] = [255, 255, 255, 255];

/// Live playback state overlaid on a key.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlaybackState {
    /// A bound sound is currently playing; draws an accent frame.
    pub active: bool,
    /// Output is muted; draws a red badge in the top-right corner.
    pub muted: bool,
    /// Playback progress in `0.0..=1.0`; drawn when [`KeyVisual::show_progress`] is set.
    pub progress: f32,
}

/// RGBA8 pixel buffer, row-major, 4 bytes per pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// Allocate an image filled with `color`.
    pub fn new(width: u32, height: u32, color: [u8; 4]) -> Self {
        let pixel_count = width as usize * height as usize;
        let mut pixels = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            pixels.extend_from_slice(&color);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Read a pixel, or `None` when `(x, y)` is outside the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize * self.width as usize + x as usize) * 4;
        let px = self.pixels.get(idx..idx + 4)?;
        Some([px[0], px[1], px[2], px[3]])
    }

    /// Write a pixel; out-of-bounds coordinates are clipped silently.
    pub fn set_pixel(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize * self.width as usize + x as usize) * 4;
        if let Some(px) = self.pixels.get_mut(idx..idx + 4) {
            px.copy_from_slice(&color);
        }
    }

    fn fill_rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: [u8; 4]) {
        for dy in 0..height as i32 {
            for dx in 0..width as i32 {
                self.set_pixel(x + dx, y + dy, color);
            }
        }
    }

    /// Mirror left-to-right.
    pub fn flip_horizontal(&self) -> Self {
        let mut out = Self::new(self.width, self.height, [0, 0, 0, 0]);
        for y in 0..self.height {
            for x in 0..self.width {
                if let Some(px) = self.pixel(x, y) {
                    out.set_pixel((self.width - 1 - x) as i32, y as i32, px);
                }
            }
        }
        out
    }

    /// Mirror top-to-bottom.
    pub fn flip_vertical(&self) -> Self {
        let mut out = Self::new(self.width, self.height, [0, 0, 0, 0]);
        for y in 0..self.height {
            for x in 0..self.width {
                if let Some(px) = self.pixel(x, y) {
                    out.set_pixel(x as i32, (self.height - 1 - y) as i32, px);
                }
            }
        }
        out
    }

    /// Rotate 90 degrees clockwise; width and height are swapped.
    pub fn rotate_90_clockwise(&self) -> Self {
        let mut out = Self::new(self.height, self.width, [0, 0, 0, 0]);
        for y in 0..self.height {
            for x in 0..self.width {
                if let Some(px) = self.pixel(x, y) {
                    out.set_pixel((self.height - 1 - y) as i32, x as i32, px);
                }
            }
        }
        out
    }

    /// Rotate 180 degrees (equivalent to both flips).
    pub fn rotate_180(&self) -> Self {
        let mut out = Self::new(self.width, self.height, [0, 0, 0, 0]);
        for y in 0..self.height {
            for x in 0..self.width {
                if let Some(px) = self.pixel(x, y) {
                    out.set_pixel(
                        (self.width - 1 - x) as i32,
                        (self.height - 1 - y) as i32,
                        px,
                    );
                }
            }
        }
        out
    }

    /// Apply a hardware upload orientation from the device descriptor table.
    pub fn rotated(&self, rotation: ImageRotation) -> Self {
        match rotation {
            ImageRotation::None => self.clone(),
            ImageRotation::Clockwise90 => self.rotate_90_clockwise(),
            ImageRotation::Rotate180 => self.rotate_180(),
        }
    }

    /// Alpha-blend `src` onto `self` with top-left corner at `(dst_x, dst_y)`.
    pub fn blit(&mut self, src: &RgbaImage, dst_x: i32, dst_y: i32) {
        for sy in 0..src.height {
            let dy = dst_y + sy as i32;
            if dy < 0 || dy >= self.height as i32 {
                continue;
            }
            for sx in 0..src.width {
                let dx = dst_x + sx as i32;
                if dx < 0 || dx >= self.width as i32 {
                    continue;
                }
                let Some(fg) = src.pixel(sx, sy) else {
                    continue;
                };
                let alpha = fg[3];
                if alpha == 0 {
                    continue;
                }
                if alpha == 255 {
                    self.set_pixel(dx, dy, fg);
                    continue;
                }
                let bg = self.pixel(dx as u32, dy as u32).unwrap_or([0, 0, 0, 255]);
                let a = u32::from(alpha);
                let inv_a = 255 - a;
                let blend = |f: u8, b: u8| -> u8 {
                    ((u32::from(f) * a + u32::from(b) * inv_a + 127) / 255) as u8
                };
                self.set_pixel(
                    dx,
                    dy,
                    [
                        blend(fg[0], bg[0]),
                        blend(fg[1], bg[1]),
                        blend(fg[2], bg[2]),
                        255,
                    ],
                );
            }
        }
    }

    /// Resize the image to `(target_width, target_height)` using bilinear sampling.
    pub fn resize_bilinear(&self, target_width: u32, target_height: u32) -> Self {
        if target_width == 0 || target_height == 0 {
            return Self::new(target_width, target_height, [0, 0, 0, 0]);
        }
        if self.width == target_width && self.height == target_height {
            return self.clone();
        }
        if self.width == 0 || self.height == 0 {
            return Self::new(target_width, target_height, [0, 0, 0, 0]);
        }

        let mut out = Self::new(target_width, target_height, [0, 0, 0, 0]);
        let x_ratio = if target_width > 1 {
            (self.width - 1) as f32 / (target_width - 1) as f32
        } else {
            0.0
        };
        let y_ratio = if target_height > 1 {
            (self.height - 1) as f32 / (target_height - 1) as f32
        } else {
            0.0
        };

        for ty in 0..target_height {
            let sy = ty as f32 * y_ratio;
            let y0 = (sy.floor() as u32).min(self.height - 1);
            let y1 = (y0 + 1).min(self.height - 1);
            let wy = sy - y0 as f32;

            for tx in 0..target_width {
                let sx = tx as f32 * x_ratio;
                let x0 = (sx.floor() as u32).min(self.width - 1);
                let x1 = (x0 + 1).min(self.width - 1);
                let wx = sx - x0 as f32;

                let p00 = self.pixel(x0, y0).unwrap_or([0; 4]);
                let p10 = self.pixel(x1, y0).unwrap_or([0; 4]);
                let p01 = self.pixel(x0, y1).unwrap_or([0; 4]);
                let p11 = self.pixel(x1, y1).unwrap_or([0; 4]);

                let mut px = [0u8; 4];
                for c in 0..4 {
                    let top = p00[c] as f32 * (1.0 - wx) + p10[c] as f32 * wx;
                    let bot = p01[c] as f32 * (1.0 - wx) + p11[c] as f32 * wx;
                    px[c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
                }
                out.set_pixel(tx as i32, ty as i32, px);
            }
        }
        out
    }
}

/// RGBA key renderer for a fixed pixel size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRenderer {
    width: u32,
    height: u32,
}

impl KeyRenderer {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Renderer sized for a physical Elgato deck; `None` for virtual or display-less decks.
    pub fn for_device(kind: DeckDeviceKind) -> Option<Self> {
        let (width, height) = DeviceDescriptor::for_kind(kind)?.key_size?;
        Some(Self::new(u32::from(width), u32::from(height)))
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Render a key visual plus live playback overlays into an RGBA buffer.
    ///
    /// When `KeyVisual::icon_path` points to a readable PNG/JPEG/GIF/BMP/WebP image,
    /// it is scaled cleanly into the key frame and composited beneath any label/overlay.
    pub fn render(&self, visual: &KeyVisual, playback: &PlaybackState) -> RgbaImage {
        let background = visual
            .background_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(DEFAULT_BACKGROUND);
        let text_color = visual
            .text_color_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(DEFAULT_TEXT_COLOR);
        let mut image = RgbaImage::new(self.width, self.height, background);
        if self.width == 0 || self.height == 0 {
            return image;
        }

        let progress_height = if visual.show_progress {
            (self.height / 10).max(6).min(self.height)
        } else {
            0
        };
        let content_height = self.height - progress_height;

        let has_icon = visual
            .icon_path
            .as_deref()
            .and_then(load_icon_rgba)
            .is_some_and(|icon| {
                if icon.width == 0 || icon.height == 0 {
                    return false;
                }
                let scale = (self.width as f32 / icon.width as f32)
                    .min(content_height as f32 / icon.height as f32);
                let dst_w = ((icon.width as f32 * scale).round() as u32).clamp(1, self.width);
                let dst_h =
                    ((icon.height as f32 * scale).round() as u32).clamp(1, content_height);
                let scaled = icon.resize_bilinear(dst_w, dst_h);
                let dst_x = ((self.width - dst_w) / 2) as i32;
                let dst_y = ((content_height - dst_h) / 2) as i32;
                image.blit(&scaled, dst_x, dst_y);
                true
            });

        if has_icon {
            if !visual.label.trim().is_empty() {
                let strip_h = (content_height / 4).clamp(14, 24).min(content_height);
                let strip_y = (content_height - strip_h) as i32;
                let overlay = RgbaImage::new(self.width, strip_h, [0, 0, 0, 175]);
                image.blit(&overlay, 0, strip_y);
                draw_label_in_band(
                    &mut image,
                    &visual.label,
                    [255, 255, 255, 255],
                    self.width,
                    strip_y,
                    strip_h,
                );
            }
        } else {
            draw_label(
                &mut image,
                &visual.label,
                text_color,
                self.width,
                content_height,
            );
        }

        if visual.show_progress {
            let bar_y = (self.height - progress_height) as i32;
            image.fill_rect(0, bar_y, self.width, progress_height, PROGRESS_TRACK_COLOR);
            let progress = playback.progress.clamp(0.0, 1.0);
            let fill_width = (progress * self.width as f32).round() as u32;
            if fill_width > 0 {
                image.fill_rect(0, bar_y, fill_width, progress_height, PROGRESS_FILL_COLOR);
            }
        }

        if playback.muted {
            draw_mute_badge(&mut image);
        }

        if playback.active {
            let border = (self.width.min(self.height) / 24).max(2);
            draw_border(&mut image, border, ACTIVE_HIGHLIGHT_COLOR);
        }

        image
    }

    /// Render for a physical device and apply its required upload rotation.
    /// Returns `None` for virtual decks and display-less devices (Pedal).
    pub fn render_for_device(
        kind: DeckDeviceKind,
        visual: &KeyVisual,
        playback: &PlaybackState,
    ) -> Option<RgbaImage> {
        let descriptor = DeviceDescriptor::for_kind(kind)?;
        let image = Self::for_device(kind)?.render(visual, playback);
        Some(image.rotated(descriptor.image_rotation))
    }
}

/// Visual content for one `200x100` dial segment on the Stream Deck+ `800x100` touchstrip.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TouchStripSegment {
    pub title: String,
    pub value: String,
    /// Optional level/progress bar in `0.0..=1.0`.
    pub progress: Option<f32>,
    pub background_hex: Option<String>,
    pub text_color_hex: Option<String>,
    pub accent_hex: Option<String>,
}

/// Renderer for the Stream Deck+ `800x100` touchstrip (full strip or `200x100` dial segments).
pub struct TouchStripRenderer;

impl TouchStripRenderer {
    pub const STRIP_WIDTH: u32 = 800;
    pub const STRIP_HEIGHT: u32 = 100;
    pub const SEGMENT_WIDTH: u32 = 200;
    pub const SEGMENT_HEIGHT: u32 = 100;

    /// Render a single `200x100` dial segment.
    pub fn render_segment(segment: &TouchStripSegment) -> RgbaImage {
        let bg = segment
            .background_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(DEFAULT_BACKGROUND);
        let fg = segment
            .text_color_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(DEFAULT_TEXT_COLOR);
        let accent = segment
            .accent_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(PROGRESS_FILL_COLOR);

        let mut img = RgbaImage::new(Self::SEGMENT_WIDTH, Self::SEGMENT_HEIGHT, bg);

        if !segment.title.trim().is_empty() {
            draw_label(&mut img, &segment.title, fg, Self::SEGMENT_WIDTH, 36);
        }

        if !segment.value.trim().is_empty() {
            let value_text = segment.value.trim();
            let scale = 2;
            let advance = 6 * scale;
            let text_w = value_text.chars().count() as u32 * advance - scale;
            let start_x = ((Self::SEGMENT_WIDTH as i32 - text_w as i32) / 2).max(4);
            draw_text(&mut img, value_text, start_x, 46, scale, fg);
        }

        if let Some(progress) = segment.progress {
            let bar_x = 16;
            let bar_y = 76;
            let bar_w = Self::SEGMENT_WIDTH - 32;
            let bar_h = 12;
            img.fill_rect(bar_x, bar_y, bar_w, bar_h, PROGRESS_TRACK_COLOR);
            let fill_w = (progress.clamp(0.0, 1.0) * bar_w as f32).round() as u32;
            if fill_w > 0 {
                img.fill_rect(bar_x, bar_y, fill_w, bar_h, accent);
            }
        }

        img
    }

    /// Render all four `200x100` dial segments into a single `800x100` touchstrip image.
    pub fn render_full(segments: &[TouchStripSegment; 4]) -> RgbaImage {
        let mut strip = RgbaImage::new(Self::STRIP_WIDTH, Self::STRIP_HEIGHT, DEFAULT_BACKGROUND);
        for (idx, segment) in segments.iter().enumerate() {
            let seg_img = Self::render_segment(segment);
            strip.blit(&seg_img, (idx as u32 * Self::SEGMENT_WIDTH) as i32, 0);
        }
        strip
    }
}

/// Visual content for the Stream Deck Neo `248x58` infobar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InfobarState {
    pub left_text: String,
    pub center_text: String,
    pub right_text: String,
    pub background_hex: Option<String>,
    pub text_color_hex: Option<String>,
    pub accent_hex: Option<String>,
}

/// Renderer for the Stream Deck Neo `248x58` infobar.
pub struct InfobarRenderer;

impl InfobarRenderer {
    pub const WIDTH: u32 = 248;
    pub const HEIGHT: u32 = 58;

    /// Render the infobar upright (`248x58` RGBA).
    pub fn render(state: &InfobarState) -> RgbaImage {
        let bg = state
            .background_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(DEFAULT_BACKGROUND);
        let fg = state
            .text_color_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(DEFAULT_TEXT_COLOR);
        let accent = state
            .accent_hex
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(PROGRESS_FILL_COLOR);

        let mut img = RgbaImage::new(Self::WIDTH, Self::HEIGHT, bg);
        // Subtle accent strip along the top edge.
        img.fill_rect(0, 0, Self::WIDTH, 3, accent);

        let scale = 2;
        let advance = 6 * scale;
        let text_y = ((Self::HEIGHT as i32 - 7 * scale as i32) / 2).max(4);

        let left = state.left_text.trim();
        if !left.is_empty() {
            draw_text(&mut img, left, 8, text_y, scale, fg);
        }

        let center = state.center_text.trim();
        if !center.is_empty() {
            let center_w = center.chars().count() as u32 * advance - scale;
            let cx = ((Self::WIDTH as i32 - center_w as i32) / 2).max(4);
            draw_text(&mut img, center, cx, text_y, scale, fg);
        }

        let right = state.right_text.trim();
        if !right.is_empty() {
            let right_w = right.chars().count() as u32 * advance - scale;
            let rx = (Self::WIDTH as i32 - right_w as i32 - 8).max(4);
            draw_text(&mut img, right, rx, text_y, scale, fg);
        }

        img
    }

    /// Render the infobar rotated 180° for direct Stream Deck Neo hardware upload.
    pub fn render_for_neo(state: &InfobarState) -> RgbaImage {
        Self::render(state).rotate_180()
    }
}

fn parse_hex_color(hex: &str) -> Option<[u8; 4]> {
    let hex = hex.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b, 255])
}

fn draw_border(image: &mut RgbaImage, thickness: u32, color: [u8; 4]) {
    let w = image.width;
    let h = image.height;
    let thickness = thickness.min(w).min(h).max(1);
    image.fill_rect(0, 0, w, thickness, color);
    image.fill_rect(0, (h - thickness) as i32, w, thickness, color);
    image.fill_rect(0, 0, thickness, h, color);
    image.fill_rect((w - thickness) as i32, 0, thickness, h, color);
}

fn draw_mute_badge(image: &mut RgbaImage) {
    let size = image.width.min(image.height);
    let radius = (size / 9).max(6) as i32;
    let margin = (size / 16).max(3) as i32;
    let cx = image.width as i32 - margin - radius;
    let cy = margin + radius;
    for y in (cy - radius)..=(cy + radius) {
        for x in (cx - radius)..=(cx + radius) {
            let dx = x - cx;
            let dy = y - cy;
            if dx * dx + dy * dy <= radius * radius {
                image.set_pixel(x, y, MUTE_BADGE_COLOR);
            }
        }
    }
    if radius >= 6 {
        draw_text(image, "M", cx - 2, cy - 3, 1, BADGE_TEXT_COLOR);
    }
}

fn load_icon_rgba(path: &std::path::Path) -> Option<RgbaImage> {
    let dyn_img = image::open(path).ok()?;
    let rgba = dyn_img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(RgbaImage {
        width,
        height,
        pixels: rgba.into_raw(),
    })
}

fn draw_label_in_band(
    image: &mut RgbaImage,
    label: &str,
    color: [u8; 4],
    area_width: u32,
    band_y: i32,
    band_height: u32,
) {
    let text = label.trim();
    if text.is_empty() || area_width < 3 || band_height < 7 {
        return;
    }
    let scale = (band_height / 14).max(1);
    let advance = 6 * scale;
    let glyph_h = 7 * scale;
    let max_chars = ((area_width.saturating_sub(6)) / advance).max(1) as usize;
    let upper: String = text.chars().map(|c| c.to_ascii_uppercase()).collect();
    let clipped: String = upper.chars().take(max_chars).collect();
    if clipped.is_empty() {
        return;
    }
    let line_width = clipped.chars().count() as u32 * advance - scale;
    let start_x = ((area_width as i32 - line_width as i32) / 2).max(0);
    let y = band_y + ((band_height as i32 - glyph_h as i32) / 2).max(0);
    draw_text(image, &clipped, start_x, y, scale, color);
}

fn draw_label(
    image: &mut RgbaImage,
    label: &str,
    color: [u8; 4],
    area_width: u32,
    area_height: u32,
) {
    let text = label.trim();
    if text.is_empty() || area_width < 3 || area_height < 7 {
        return;
    }
    let scale = (area_width.min(area_height) / 32).max(1);
    let advance = 6 * scale;
    let line_height = 9 * scale;
    let max_chars = ((area_width.saturating_sub(4)) / advance).max(1) as usize;
    let lines = wrap_text(text, max_chars);
    let max_lines = ((area_height.saturating_sub(4)) / line_height).max(1) as usize;
    let lines = &lines[..lines.len().min(max_lines)];
    let total_height = (lines.len() as u32) * line_height - scale;
    let start_y = ((area_height as i32 - total_height as i32) / 2).max(0);

    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let line_width = line.chars().count() as u32 * advance - scale;
        let start_x = ((area_width as i32 - line_width as i32) / 2).max(0);
        let y = start_y + i as i32 * line_height as i32;
        draw_text(image, line, start_x, y, scale, color);
    }
}

fn wrap_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let word: String = word.chars().map(|c| c.to_ascii_uppercase()).collect();
        let chars: Vec<char> = word.chars().collect();
        if chars.len() > max_chars {
            for chunk in chars.chunks(max_chars) {
                push_wrapped_line(&mut lines, &chunk.iter().collect::<String>(), max_chars);
            }
        } else {
            push_wrapped_line(&mut lines, &word, max_chars);
        }
    }
    lines
}

fn push_wrapped_line(lines: &mut Vec<String>, word: &str, max_chars: usize) {
    if let Some(last) = lines.last_mut() {
        let last_len = last.chars().count();
        let word_len = word.chars().count();
        if last_len > 0 && last_len + 1 + word_len <= max_chars {
            last.push(' ');
            last.push_str(word);
            return;
        }
    }
    lines.push(word.to_string());
}

fn draw_text(image: &mut RgbaImage, text: &str, x: i32, y: i32, scale: u32, color: [u8; 4]) {
    let mut cursor_x = x;
    for ch in text.chars() {
        let glyph = glyph(ch);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if bits & (1 << (4 - col)) != 0 {
                    image.fill_rect(
                        cursor_x + (col * scale) as i32,
                        y + (row as u32 * scale) as i32,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
        cursor_x += (6 * scale) as i32;
    }
}

/// 5x7 bitmap font, rows top to bottom, bit 4 is the leftmost column.
/// Lowercase letters map to uppercase; unknown characters render as `?`.
fn glyph(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        ' ' => [0, 0, 0, 0, 0, 0, 0],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '3' => [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        '?' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
        '.' => [0, 0, 0, 0, 0, 0b00110, 0b00110],
        ',' => [0, 0, 0, 0, 0b00110, 0b00100, 0b01000],
        ':' => [0, 0b00110, 0b00110, 0, 0b00110, 0b00110, 0],
        ';' => [0, 0b00110, 0b00110, 0, 0b00110, 0b00100, 0b01000],
        '-' => [0, 0, 0, 0b11111, 0, 0, 0],
        '_' => [0, 0, 0, 0, 0, 0, 0b11111],
        '+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        '/' => [
            0b00001, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b10000,
        ],
        '\\' => [
            0b10000, 0b10000, 0b01000, 0b00100, 0b00010, 0b00001, 0b00001,
        ],
        '\'' => [0b00100, 0b00100, 0, 0, 0, 0, 0],
        '"' => [0b01010, 0b01010, 0, 0, 0, 0, 0],
        '(' => [
            0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010,
        ],
        ')' => [
            0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000,
        ],
        '[' => [
            0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110,
        ],
        ']' => [
            0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '%' => [
            0b11000, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b00011,
        ],
        '&' => [
            0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101,
        ],
        '*' => [0, 0b10101, 0b01110, 0b11111, 0b01110, 0b10101, 0],
        '=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        '>' => [
            0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000,
        ],
        '<' => [
            0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010,
        ],
        '@' => [
            0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110,
        ],
        '~' => [0, 0, 0b01000, 0b10101, 0b00010, 0, 0],
        _ => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visual(label: &str) -> KeyVisual {
        KeyVisual {
            label: label.into(),
            ..Default::default()
        }
    }

    fn count_color(image: &RgbaImage, color: [u8; 4]) -> usize {
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| **px == color)
            .count()
    }

    #[test]
    fn renders_background_and_label_text() {
        let renderer = KeyRenderer::new(72, 72);
        let mut v = visual("Play");
        v.background_hex = Some("#112233".into());
        v.text_color_hex = Some("#ffcc00".into());

        let image = renderer.render(&v, &PlaybackState::default());
        assert_eq!(image.width, 72);
        assert_eq!(image.height, 72);
        assert_eq!(image.pixels.len(), 72 * 72 * 4);
        assert_eq!(image.pixel(2, 2), Some([0x11, 0x22, 0x33, 255]));
        assert!(count_color(&image, [0xff, 0xcc, 0x00, 255]) > 0);

        let blank = renderer.render(&visual(""), &PlaybackState::default());
        assert_eq!(count_color(&blank, DEFAULT_TEXT_COLOR), 0);
        assert_eq!(count_color(&blank, DEFAULT_BACKGROUND), 72 * 72);
    }

    #[test]
    fn invalid_colors_fall_back_to_defaults() {
        let renderer = KeyRenderer::new(16, 16);
        let mut v = visual("x");
        v.background_hex = Some("nope".into());
        v.text_color_hex = Some("#12345".into());
        let image = renderer.render(&v, &PlaybackState::default());
        assert_eq!(image.pixel(0, 0), Some(DEFAULT_BACKGROUND));
        assert!(count_color(&image, DEFAULT_TEXT_COLOR) > 0);
    }

    #[test]
    fn progress_bar_tracks_clamped_progress() {
        let renderer = KeyRenderer::new(80, 80);
        let mut v = visual("");
        v.background_hex = Some("#000000".into());
        v.show_progress = true;
        let bar_y = 76;

        let half = renderer.render(
            &v,
            &PlaybackState {
                progress: 0.5,
                ..Default::default()
            },
        );
        assert_eq!(half.pixel(5, bar_y), Some(PROGRESS_FILL_COLOR));
        assert_eq!(half.pixel(39, bar_y), Some(PROGRESS_FILL_COLOR));
        assert_eq!(half.pixel(40, bar_y), Some(PROGRESS_TRACK_COLOR));
        assert_eq!(half.pixel(75, bar_y), Some(PROGRESS_TRACK_COLOR));

        let empty = renderer.render(
            &v,
            &PlaybackState {
                progress: -2.0,
                ..Default::default()
            },
        );
        assert_eq!(empty.pixel(5, bar_y), Some(PROGRESS_TRACK_COLOR));

        let full = renderer.render(
            &v,
            &PlaybackState {
                progress: 2.0,
                ..Default::default()
            },
        );
        assert_eq!(full.pixel(75, bar_y), Some(PROGRESS_FILL_COLOR));

        v.show_progress = false;
        let hidden = renderer.render(
            &v,
            &PlaybackState {
                progress: 0.5,
                ..Default::default()
            },
        );
        assert_eq!(hidden.pixel(5, bar_y), Some([0, 0, 0, 255]));
        assert_eq!(count_color(&hidden, PROGRESS_FILL_COLOR), 0);
    }

    #[test]
    fn active_highlight_and_mute_badge_are_overlaid() {
        let renderer = KeyRenderer::new(80, 80);
        let mut v = visual("");
        v.background_hex = Some("#000000".into());

        let idle = renderer.render(&v, &PlaybackState::default());
        assert_eq!(idle.pixel(0, 40), Some([0, 0, 0, 255]));
        assert_eq!(count_color(&idle, ACTIVE_HIGHLIGHT_COLOR), 0);
        assert_eq!(count_color(&idle, MUTE_BADGE_COLOR), 0);

        let active = renderer.render(
            &v,
            &PlaybackState {
                active: true,
                ..Default::default()
            },
        );
        assert_eq!(active.pixel(0, 40), Some(ACTIVE_HIGHLIGHT_COLOR));
        assert_eq!(active.pixel(40, 0), Some(ACTIVE_HIGHLIGHT_COLOR));
        assert_eq!(active.pixel(40, 40), Some([0, 0, 0, 255]));

        let muted = renderer.render(
            &v,
            &PlaybackState {
                muted: true,
                ..Default::default()
            },
        );
        assert!(count_color(&muted, MUTE_BADGE_COLOR) > 0);
        assert!(count_color(&muted, BADGE_TEXT_COLOR) > 0);
        assert_eq!(muted.pixel(0, 40), Some([0, 0, 0, 255]));
    }

    #[test]
    fn pixel_transforms_flip_and_rotate_correctly() {
        // 2 wide x 3 high: [A B / C D / E F]
        let a = [1, 0, 0, 255];
        let b = [2, 0, 0, 255];
        let c = [3, 0, 0, 255];
        let d = [4, 0, 0, 255];
        let e = [5, 0, 0, 255];
        let f = [6, 0, 0, 255];
        let mut img = RgbaImage::new(2, 3, [0; 4]);
        for (i, px) in [a, b, c, d, e, f].into_iter().enumerate() {
            img.set_pixel((i % 2) as i32, (i / 2) as i32, px);
        }

        let h = img.flip_horizontal();
        assert_eq!((h.width, h.height), (2, 3));
        assert_eq!(h.pixel(0, 0), Some(b));
        assert_eq!(h.pixel(1, 0), Some(a));
        assert_eq!(h.pixel(0, 2), Some(f));
        assert_eq!(h.pixel(1, 2), Some(e));

        let v = img.flip_vertical();
        assert_eq!(v.pixel(0, 0), Some(e));
        assert_eq!(v.pixel(1, 0), Some(f));
        assert_eq!(v.pixel(0, 2), Some(a));

        let r180 = img.rotate_180();
        assert_eq!(r180, img.flip_horizontal().flip_vertical());
        assert_eq!(r180.pixel(0, 0), Some(f));
        assert_eq!(r180.pixel(1, 2), Some(a));
        assert_eq!(r180.rotate_180(), img);

        let r90 = img.rotate_90_clockwise();
        assert_eq!((r90.width, r90.height), (3, 2));
        assert_eq!(r90.pixel(0, 0), Some(e));
        assert_eq!(r90.pixel(1, 0), Some(c));
        assert_eq!(r90.pixel(2, 0), Some(a));
        assert_eq!(r90.pixel(0, 1), Some(f));
        assert_eq!(r90.pixel(1, 1), Some(d));
        assert_eq!(r90.pixel(2, 1), Some(b));
        assert_eq!(r90.rotate_90_clockwise(), r180);
        let r270 = r90.rotate_90_clockwise().rotate_90_clockwise();
        assert_eq!(r270, r180.rotate_90_clockwise());
        assert_eq!(r270.rotate_90_clockwise(), img);

        assert_eq!(img.rotated(ImageRotation::None), img);
        assert_eq!(img.rotated(ImageRotation::Rotate180), r180);
        assert_eq!(img.rotated(ImageRotation::Clockwise90), r90);
    }

    #[test]
    fn render_for_device_uses_descriptor_size_and_rotation() {
        let v = visual("Play");
        let state = PlaybackState {
            active: true,
            muted: true,
            progress: 0.25,
        };
        let mut v_progress = v.clone();
        v_progress.show_progress = true;

        let plus = KeyRenderer::render_for_device(DeckDeviceKind::ElgatoPlus, &v_progress, &state)
            .expect("plus renders");
        assert_eq!((plus.width, plus.height), (120, 120));
        assert_eq!(plus, KeyRenderer::new(120, 120).render(&v_progress, &state));

        let mini = KeyRenderer::render_for_device(DeckDeviceKind::ElgatoMini, &v_progress, &state)
            .expect("mini renders");
        assert_eq!((mini.width, mini.height), (80, 80));
        assert_eq!(
            mini,
            KeyRenderer::new(80, 80)
                .render(&v_progress, &state)
                .rotate_90_clockwise()
        );

        let mk2 = KeyRenderer::render_for_device(DeckDeviceKind::ElgatoMk2, &v_progress, &state)
            .expect("mk2 renders");
        assert_eq!((mk2.width, mk2.height), (72, 72));
        assert_eq!(
            mk2,
            KeyRenderer::new(72, 72)
                .render(&v_progress, &state)
                .rotate_180()
        );

        assert!(KeyRenderer::render_for_device(DeckDeviceKind::ElgatoPedal, &v, &state).is_none());
        assert!(
            KeyRenderer::render_for_device(
                DeckDeviceKind::Virtual { rows: 3, cols: 5 },
                &v,
                &state
            )
            .is_none()
        );
        assert!(KeyRenderer::for_device(DeckDeviceKind::ElgatoPedal).is_none());
        assert_eq!(
            KeyRenderer::for_device(DeckDeviceKind::ElgatoNeo),
            Some(KeyRenderer::new(96, 96))
        );
    }

    #[test]
    fn font_glyphs_fit_five_bit_rows() {
        for ch in (' '..='~').chain(['\u{00e9}', '\n']) {
            let rows = glyph(ch);
            assert!(rows.iter().all(|row| *row <= 0b11111), "glyph {ch:?}");
        }
        assert_eq!(glyph(' '), [0; 7]);
        assert_eq!(glyph('a'), glyph('A'));
        assert_ne!(glyph('A'), [0; 7]);
    }

    #[test]
    fn touchstrip_renderer_produces_segment_and_full_dimensions() {
        let seg = TouchStripSegment {
            title: "MIC".into(),
            value: "75%".into(),
            progress: Some(0.75),
            background_hex: Some("#101020".into()),
            text_color_hex: Some("#ffffff".into()),
            accent_hex: Some("#00ff88".into()),
        };
        let seg_img = TouchStripRenderer::render_segment(&seg);
        assert_eq!((seg_img.width, seg_img.height), (200, 100));
        assert!(count_color(&seg_img, [0x00, 0xff, 0x88, 255]) > 0);
        assert!(count_color(&seg_img, [0xff, 0xff, 0xff, 255]) > 0);

        let full = TouchStripRenderer::render_full(&[
            seg.clone(),
            TouchStripSegment::default(),
            TouchStripSegment::default(),
            TouchStripSegment::default(),
        ]);
        assert_eq!((full.width, full.height), (800, 100));
        assert_eq!(full.pixel(0, 0), Some([0x10, 0x10, 0x20, 255]));
        assert_eq!(full.pixel(200, 0), Some(DEFAULT_BACKGROUND));
    }

    #[test]
    fn infobar_renderer_produces_248x58_and_rotated_variant() {
        let state = InfobarState {
            left_text: "<".into(),
            center_text: "PAGE 1".into(),
            right_text: ">".into(),
            background_hex: Some("#000000".into()),
            text_color_hex: Some("#ffffff".into()),
            accent_hex: Some("#38bdf8".into()),
        };
        let img = InfobarRenderer::render(&state);
        assert_eq!((img.width, img.height), (248, 58));
        assert_eq!(img.pixel(10, 0), Some([0x38, 0xbd, 0xf8, 255]));
        assert!(count_color(&img, [255, 255, 255, 255]) > 0);

        let rotated = InfobarRenderer::render_for_neo(&state);
        assert_eq!((rotated.width, rotated.height), (248, 58));
        assert_eq!(rotated, img.rotate_180());
        // Top accent bar moved to bottom after 180° rotation.
        assert_eq!(rotated.pixel(10, 57), Some([0x38, 0xbd, 0xf8, 255]));
    }

    #[test]
    fn render_composites_png_icon_onto_key_lcd() {
        let icon_path = std::env::temp_dir().join(format!(
            "deckpad-key-icon-{}.png",
            uuid::Uuid::new_v4()
        ));
        let mut png = image::RgbaImage::new(16, 16);
        for pixel in png.pixels_mut() {
            *pixel = image::Rgba([0xE0, 0x20, 0x20, 0xFF]);
        }
        png.save(&icon_path).expect("save test icon png");

        let visual = KeyVisual {
            label: "Open".into(),
            icon_path: Some(icon_path.clone()),
            background_hex: Some("#000000".into()),
            text_color_hex: None,
            show_progress: false,
        };
        let rendered = KeyRenderer::new(72, 72).render(&visual, &PlaybackState::default());
        let _ = std::fs::remove_file(&icon_path);

        // Center of the key should show the composited red icon pixels.
        assert_eq!(rendered.pixel(36, 24), Some([0xE0, 0x20, 0x20, 0xFF]));
        // Bottom label band should contain white label pixels over a darkened strip.
        assert!(count_color(&rendered, [255, 255, 255, 255]) > 0);
    }
}
