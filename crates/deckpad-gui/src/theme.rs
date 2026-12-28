//! Quiet studio theme, palette tokens, and Windows system-font loading.

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, TextStyle, Ui, Vec2,
};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

/// Palette tokens for the studio dark theme with one warm amber accent and Apple HIG contrast.
pub mod colors {
    use eframe::egui::Color32;

    pub const PAGE: Color32 = Color32::from_rgb(0x0B, 0x0C, 0x0E);
    pub const RAISED: Color32 = Color32::from_rgb(0x15, 0x16, 0x1A);
    pub const INTERACTIVE: Color32 = Color32::from_rgb(0x1F, 0x21, 0x27);
    pub const ACTIVE: Color32 = Color32::from_rgb(0x2A, 0x2D, 0x35);
    pub const PRESSED: Color32 = Color32::from_rgb(0x32, 0x36, 0x40);
    pub const HAIRLINE: Color32 = Color32::from_rgb(0x2D, 0x30, 0x39);
    pub const TEXT: Color32 = Color32::from_rgb(0xF2, 0xF4, 0xF8);
    /// Softened secondary label (~7.3:1 on PAGE, ~6.4:1 on RAISED).
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x9E, 0xA4, 0xB0);
    pub const TEXT_DISABLED: Color32 = Color32::from_rgb(0x6E, 0x74, 0x80);

    /// Warm studio amber, reserved for primary actions, active playback, and focus rings.
    pub const ACCENT: Color32 = Color32::from_rgb(0xE8, 0x9B, 0x2D);
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0xF2, 0xAD, 0x47);
    pub const ACCENT_PRESSED: Color32 = Color32::from_rgb(0xC9, 0x82, 0x1E);
    pub const TEXT_ON_ACCENT: Color32 = Color32::from_rgb(0x0B, 0x0C, 0x0E);

    /// Accessible destructive button fills (4.85:1+ with white text).
    pub const DESTRUCTIVE: Color32 = Color32::from_rgb(0xD8, 0x3B, 0x31);
    pub const DESTRUCTIVE_HOVER: Color32 = Color32::from_rgb(0xE5, 0x49, 0x3F);
    pub const DESTRUCTIVE_PRESSED: Color32 = Color32::from_rgb(0xB9, 0x2F, 0x26);
    pub const TEXT_ON_DESTRUCTIVE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);

    /// Apple dark-mode semantic status colors (always paired with shape + text).
    pub const CONNECTED: Color32 = Color32::from_rgb(0x30, 0xD1, 0x58);
    pub const WARNING: Color32 = Color32::from_rgb(0xFF, 0x9F, 0x0A);
    pub const ERROR: Color32 = Color32::from_rgb(0xFF, 0x45, 0x3A);
}

pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;

pub const RADIUS: u8 = 8;
pub const RADIUS_LG: u8 = 12;
pub const TOP_BAR_HEIGHT: f32 = 48.0;
pub const TRANSPORT_BAR_HEIGHT: f32 = 54.0;
pub const SIDEBAR_WIDTH: f32 = 188.0;
pub const TABLE_ROW_HEIGHT: f32 = 36.0;
pub const CLIP_EDITOR_HEIGHT: f32 = 324.0;
pub const INSPECTOR_WIDTH: f32 = 400.0;

/// Windows system font files loaded when present; built-in egui fonts stay as fallback.
pub const FONT_FILES: [(&str, &str); 3] = [
    ("segoeui", r"C:\Windows\Fonts\segoeui.ttf"),
    ("segoeuib", r"C:\Windows\Fonts\segoeuib.ttf"),
    ("consola", r"C:\Windows\Fonts\consola.ttf"),
];
pub const BOLD_FAMILY_NAME: &str = "DeckPad Bold";

fn push_unique(list: &mut Vec<String>, name: &str) {
    if !list.iter().any(|existing| existing == name) {
        list.push(name.to_string());
    }
}

/// Build font definitions from the Windows system fonts when available, keeping the
/// built-in fonts as fallback for every family.
pub fn build_font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut loaded: Vec<&str> = Vec::new();
    for (name, path) in FONT_FILES {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
            loaded.push(name);
        }
    }

    let existing_proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let existing_monospace = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let mut proportional = Vec::new();
    if loaded.contains(&"segoeui") {
        push_unique(&mut proportional, "segoeui");
    }
    for name in &existing_proportional {
        push_unique(&mut proportional, name);
    }

    let mut bold = Vec::new();
    if loaded.contains(&"segoeuib") {
        push_unique(&mut bold, "segoeuib");
    }
    for name in &proportional {
        push_unique(&mut bold, name);
    }

    let mut monospace = Vec::new();
    if loaded.contains(&"consola") {
        push_unique(&mut monospace, "consola");
    }
    for name in &existing_monospace {
        push_unique(&mut monospace, name);
    }

    fonts
        .families
        .insert(FontFamily::Proportional, proportional);
    fonts.families.insert(FontFamily::Monospace, monospace);
    fonts
        .families
        .insert(FontFamily::Name(BOLD_FAMILY_NAME.into()), bold);
    fonts
}

pub fn bold_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD_FAMILY_NAME.into()))
}

/// Apply the custom fonts, palette, radii, and spacing scale to an egui context.
pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(build_font_definitions());
    ctx.set_theme(egui::Theme::Dark);

    let text_styles = BTreeMap::from([
        (TextStyle::Small, FontId::proportional(11.5)),
        (TextStyle::Body, FontId::proportional(13.5)),
        (TextStyle::Monospace, FontId::monospace(12.5)),
        (TextStyle::Button, FontId::proportional(13.0)),
        (TextStyle::Heading, bold_font(16.0)),
    ]);

    ctx.all_styles_mut(|style| {
        style.text_styles = text_styles.clone();
        style.spacing.item_spacing = Vec2::new(SPACE_2, SPACE_2);
        style.spacing.button_padding = Vec2::new(10.0, 6.0);
        style.spacing.combo_width = 240.0;
        style.spacing.slider_width = 140.0;
        style.spacing.interact_size = Vec2::new(32.0, 28.0);

        let mut visuals = egui::Visuals::dark();
        visuals.dark_mode = true;
        visuals.panel_fill = colors::PAGE;
        visuals.window_fill = colors::RAISED;
        visuals.window_stroke = Stroke::new(1.0, colors::HAIRLINE);
        visuals.window_corner_radius = CornerRadius::same(RADIUS);
        visuals.menu_corner_radius = CornerRadius::same(RADIUS);
        visuals.window_shadow = egui::Shadow::NONE;
        visuals.popup_shadow = egui::Shadow::NONE;
        visuals.faint_bg_color = colors::RAISED;
        visuals.extreme_bg_color = colors::INTERACTIVE;
        visuals.text_edit_bg_color = Some(colors::INTERACTIVE);
        visuals.weak_text_color = Some(colors::TEXT_SECONDARY);
        visuals.warn_fg_color = colors::WARNING;
        visuals.error_fg_color = colors::ERROR;
        visuals.hyperlink_color = colors::TEXT;
        visuals.selection.bg_fill = colors::ACTIVE;
        visuals.selection.stroke = Stroke::new(1.0, colors::TEXT);
        visuals.text_cursor.stroke = Stroke::new(1.0, colors::TEXT);
        visuals.slider_trailing_fill = false;

        let corner = CornerRadius::same(RADIUS);
        let mut noninteractive = visuals.widgets.noninteractive;
        noninteractive.bg_fill = colors::RAISED;
        noninteractive.weak_bg_fill = colors::RAISED;
        noninteractive.bg_stroke = Stroke::new(1.0, colors::HAIRLINE);
        noninteractive.fg_stroke = Stroke::new(1.0, colors::TEXT);
        noninteractive.corner_radius = corner;
        noninteractive.expansion = 0.0;
        visuals.widgets.noninteractive = noninteractive;

        let mut inactive = visuals.widgets.inactive;
        inactive.bg_fill = colors::INTERACTIVE;
        inactive.weak_bg_fill = colors::INTERACTIVE;
        inactive.bg_stroke = Stroke::NONE;
        inactive.fg_stroke = Stroke::new(1.0, colors::TEXT);
        inactive.corner_radius = corner;
        inactive.expansion = 0.0;
        visuals.widgets.inactive = inactive;

        let mut hovered = visuals.widgets.hovered;
        hovered.bg_fill = colors::ACTIVE;
        hovered.weak_bg_fill = colors::ACTIVE;
        hovered.bg_stroke = Stroke::NONE;
        hovered.fg_stroke = Stroke::new(1.0, colors::TEXT);
        hovered.corner_radius = corner;
        hovered.expansion = 0.0;
        visuals.widgets.hovered = hovered;

        let mut active = visuals.widgets.active;
        active.bg_fill = colors::ACTIVE;
        active.weak_bg_fill = colors::ACTIVE;
        active.bg_stroke = Stroke::NONE;
        active.fg_stroke = Stroke::new(1.0, colors::TEXT);
        active.corner_radius = corner;
        active.expansion = 0.0;
        visuals.widgets.active = active;
        visuals.widgets.open = active;

        style.visuals = visuals;
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Destructive,
}

fn button_colors(
    kind: ButtonKind,
    enabled: bool,
    hovered: bool,
    pressed: bool,
) -> (Color32, Color32) {
    if !enabled {
        let fill = match kind {
            ButtonKind::Ghost => Color32::TRANSPARENT,
            ButtonKind::Primary | ButtonKind::Secondary | ButtonKind::Destructive => colors::RAISED,
        };
        return (fill, colors::TEXT_DISABLED);
    }
    match kind {
        ButtonKind::Primary => (
            if pressed {
                colors::ACCENT_PRESSED
            } else if hovered {
                colors::ACCENT_HOVER
            } else {
                colors::ACCENT
            },
            colors::TEXT_ON_ACCENT,
        ),
        ButtonKind::Secondary => (
            if pressed {
                colors::PRESSED
            } else if hovered {
                colors::ACTIVE
            } else {
                colors::INTERACTIVE
            },
            colors::TEXT,
        ),
        ButtonKind::Ghost => (
            if pressed {
                colors::ACTIVE
            } else if hovered {
                colors::INTERACTIVE
            } else {
                Color32::TRANSPARENT
            },
            if hovered || pressed {
                colors::TEXT
            } else {
                colors::TEXT_SECONDARY
            },
        ),
        ButtonKind::Destructive => (
            if pressed {
                colors::DESTRUCTIVE_PRESSED
            } else if hovered {
                colors::DESTRUCTIVE_HOVER
            } else {
                colors::DESTRUCTIVE
            },
            colors::TEXT_ON_DESTRUCTIVE,
        ),
    }
}

/// Draw a subtle focus ring around a control when keyboard-focused.
fn paint_focus_ring(ui: &Ui, rect: Rect, radius: u8, focused: bool) {
    if focused {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(radius.saturating_add(1)),
            Stroke::new(1.5, colors::ACCENT),
            StrokeKind::Outside,
        );
    }
}

/// Studio button with distinct hover/press states, 28px minimum hit target, and keyboard focus ring.
pub fn button(ui: &mut Ui, label: &str, kind: ButtonKind, enabled: bool) -> Response {
    let font = if matches!(kind, ButtonKind::Primary | ButtonKind::Destructive) {
        bold_font(13.0)
    } else {
        FontId::proportional(13.0)
    };
    let padding = if kind == ButtonKind::Ghost {
        Vec2::new(10.0, 5.0)
    } else {
        Vec2::new(14.0, 6.0)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, colors::TEXT);
    let size = Vec2::new(
        (galley.size().x + padding.x * 2.0).max(28.0),
        (galley.size().y + padding.y * 2.0).max(28.0),
    );
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let (fill, text_color) = button_colors(kind, enabled, hovered, pressed);

    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), fill);
        if kind == ButtonKind::Secondary && enabled {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(RADIUS),
                Stroke::new(1.0, colors::HAIRLINE),
                StrokeKind::Inside,
            );
        }
    }
    paint_focus_ring(ui, rect, RADIUS, enabled && response.has_focus());
    ui.painter().galley_with_override_text_color(
        rect.center() - galley.size() / 2.0,
        galley,
        text_color,
    );
    if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Grouped macOS-style rounded card container for Settings and Inspector sections.
pub fn settings_card(ui: &mut Ui, title: &str, add_contents: impl FnOnce(&mut Ui)) {
    ui.label(
        RichText::new(title)
            .font(bold_font(13.5))
            .color(colors::TEXT),
    );
    ui.add_space(6.0);
    egui::Frame::new()
        .fill(colors::RAISED)
        .stroke(Stroke::new(1.0, colors::HAIRLINE))
        .corner_radius(CornerRadius::same(RADIUS_LG))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width((ui.available_width()).max(200.0));
            add_contents(ui);
        });
}

/// Status badge pairing a geometric dot with text (never conveying state by color alone).
pub fn status_pill(ui: &mut Ui, label: &str, dot_color: Color32, tooltip: &str) -> Response {
    let font = FontId::proportional(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, colors::TEXT);
    let dot_diameter = 7.0;
    let gap = 7.0;
    let pad_x = 10.0;
    let size = Vec2::new(
        pad_x * 2.0 + dot_diameter + gap + galley.size().x,
        28.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(14), colors::RAISED);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(1.0, colors::HAIRLINE),
        StrokeKind::Inside,
    );
    let dot_center = egui::pos2(rect.left() + pad_x + dot_diameter * 0.5, rect.center().y);
    ui.painter()
        .circle_filled(dot_center, dot_diameter * 0.5, dot_color);
    ui.painter().galley_with_override_text_color(
        egui::pos2(
            rect.left() + pad_x + dot_diameter + gap,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        colors::TEXT,
    );
    response.on_hover_text(tooltip)
}

/// Palette button painted inside an exact rectangle (used by table rows).
pub fn button_in_rect(
    ui: &mut Ui,
    rect: Rect,
    id_salt: impl egui::AsIdSalt,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, ui.make_persistent_id(id_salt), sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let (fill, text_color) = button_colors(kind, enabled, hovered, pressed);
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), fill);
    }
    let font = if kind == ButtonKind::Primary {
        bold_font(12.5)
    } else {
        FontId::proportional(12.5)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, colors::TEXT);
    ui.painter().galley_with_override_text_color(
        rect.center() - galley.size() / 2.0,
        galley,
        text_color,
    );
    if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Segmented choice button used for routing, units, and playback mode controls (28px hit target).
pub fn choice_button(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let font = if selected {
        bold_font(12.5)
    } else {
        FontId::proportional(12.5)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, colors::TEXT);
    let padding = Vec2::new(12.0, 5.0);
    let size = Vec2::new(
        galley.size().x + padding.x * 2.0,
        (galley.size().y + padding.y * 2.0).max(28.0),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let pressed = response.is_pointer_button_down_on();
    let fill = if selected {
        colors::ACTIVE
    } else if pressed {
        colors::PRESSED
    } else if response.hovered() {
        colors::INTERACTIVE
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), fill);
        if selected {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(RADIUS),
                Stroke::new(1.0, colors::HAIRLINE),
                StrokeKind::Inside,
            );
        }
    }
    paint_focus_ring(ui, rect, RADIUS, response.has_focus());
    let text_color = if selected || response.hovered() {
        colors::TEXT
    } else {
        colors::TEXT_SECONDARY
    };
    ui.painter().galley_with_override_text_color(
        rect.center() - galley.size() / 2.0,
        galley,
        text_color,
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Tab button with an amber underline when active.
pub fn tab(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let font = if selected {
        bold_font(13.0)
    } else {
        FontId::proportional(13.0)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, colors::TEXT);
    let padding = Vec2::new(12.0, 0.0);
    let size = Vec2::new(
        galley.size().x + padding.x * 2.0,
        TOP_BAR_HEIGHT - 1.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if !selected && response.hovered() {
        ui.painter()
            .rect_filled(rect.shrink2(Vec2::new(0.0, 8.0)), CornerRadius::same(4), colors::INTERACTIVE);
    }
    let text_color = if selected || response.hovered() {
        colors::TEXT
    } else {
        colors::TEXT_SECONDARY
    };
    ui.painter().galley_with_override_text_color(
        rect.center() - galley.size() / 2.0,
        galley,
        text_color,
    );
    if selected {
        ui.painter().hline(
            rect.x_range().shrink(4.0),
            rect.bottom() - 1.0,
            Stroke::new(2.0, colors::ACCENT),
        );
    }
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Single-line text input on an interactive surface with a 28px hit target and focus ring.
pub fn text_input(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    let frame_resp = egui::Frame::new()
        .fill(colors::INTERACTIVE)
        .stroke(Stroke::new(1.0, colors::HAIRLINE))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(width)
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::ZERO)
                    .text_color(colors::TEXT)
                    .font(FontId::proportional(13.0)),
            )
        });
    paint_focus_ring(
        ui,
        frame_resp.response.rect,
        RADIUS,
        frame_resp.inner.has_focus(),
    );
    frame_resp.inner
}

/// Accessible 28px toggle switch with a text label (Apple dark-mode pill switch).
pub fn checkbox(ui: &mut Ui, checked: &mut bool, label: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(13.0), colors::TEXT);
    let track_w = 34.0;
    let track_h = 20.0;
    let gap = 10.0;
    let size = Vec2::new(track_w + gap + galley.size().x, 28.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    let track_rect = Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - track_h / 2.0),
        Vec2::new(track_w, track_h),
    );
    let track_fill = if *checked {
        colors::CONNECTED
    } else if response.hovered() {
        colors::ACTIVE
    } else {
        colors::INTERACTIVE
    };
    ui.painter()
        .rect_filled(track_rect, CornerRadius::same(10), track_fill);
    if !*checked {
        ui.painter().rect_stroke(
            track_rect,
            CornerRadius::same(10),
            Stroke::new(1.0, colors::HAIRLINE),
            StrokeKind::Inside,
        );
    }
    paint_focus_ring(ui, track_rect, 10, response.has_focus());
    let knob_r = 7.5;
    let knob_x = if *checked {
        track_rect.right() - 10.0
    } else {
        track_rect.left() + 10.0
    };
    ui.painter().circle_filled(
        egui::pos2(knob_x, track_rect.center().y),
        knob_r,
        Color32::WHITE,
    );
    ui.painter().galley_with_override_text_color(
        egui::pos2(
            track_rect.right() + gap,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        colors::TEXT,
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Horizontal monochrome slider without built-in value chrome.
pub fn slider(ui: &mut Ui, value: &mut f32, range: RangeInclusive<f32>, width: f32) -> Response {
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::click_and_drag());
    let min = *range.start();
    let max = *range.end();
    let span = (max - min).max(f32::EPSILON);

    if response.has_focus() {
        let step = span / 100.0;
        let delta = ui.input(|input| {
            if input.key_pressed(egui::Key::ArrowLeft) || input.key_pressed(egui::Key::ArrowDown)
            {
                -step
            } else if input.key_pressed(egui::Key::ArrowRight)
                || input.key_pressed(egui::Key::ArrowUp)
            {
                step
            } else {
                0.0
            }
        });
        if delta != 0.0 {
            *value = (*value + delta).clamp(min, max);
            response.mark_changed();
        }
    }

    if (response.dragged() || response.clicked())
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let pad = 6.0;
        let left = rect.left() + pad;
        let right = rect.right() - pad;
        let fraction = ((pointer.x - left) / (right - left).max(1.0)).clamp(0.0, 1.0);
        let new_value = min + fraction * span;
        if (new_value - *value).abs() > f32::EPSILON {
            *value = new_value;
            response.mark_changed();
        }
    }

    let fraction = ((*value - min) / span).clamp(0.0, 1.0);
    let pad = 6.0;
    let track_rect = Rect::from_min_max(
        egui::pos2(rect.left() + pad, rect.center().y - 2.0),
        egui::pos2(rect.right() - pad, rect.center().y + 2.0),
    );
    ui.painter()
        .rect_filled(track_rect, CornerRadius::same(2), colors::INTERACTIVE);
    let handle_x = track_rect.left() + track_rect.width() * fraction;
    if fraction > 0.0 {
        let fill_rect = Rect::from_min_max(
            track_rect.min,
            egui::pos2(handle_x, track_rect.max.y),
        );
        ui.painter()
            .rect_filled(fill_rect, CornerRadius::same(2), colors::TEXT_SECONDARY);
    }
    let handle_fill = if response.dragged() || response.hovered() {
        colors::TEXT
    } else {
        colors::TEXT_SECONDARY
    };
    ui.painter()
        .circle_filled(egui::pos2(handle_x, rect.center().y), 6.0, handle_fill);
    ui.painter().circle_stroke(
        egui::pos2(handle_x, rect.center().y),
        6.0,
        Stroke::new(1.0, colors::PAGE),
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Color32) -> f64 {
        let lin = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn palette_tokens_match_studio_hex_values() {
        assert_eq!(colors::PAGE, Color32::from_rgb(0x0B, 0x0C, 0x0E));
        assert_eq!(colors::RAISED, Color32::from_rgb(0x15, 0x16, 0x1A));
        assert_eq!(colors::INTERACTIVE, Color32::from_rgb(0x1F, 0x21, 0x27));
        assert_eq!(colors::ACTIVE, Color32::from_rgb(0x2A, 0x2D, 0x35));
        assert_eq!(colors::PRESSED, Color32::from_rgb(0x32, 0x36, 0x40));
        assert_eq!(colors::HAIRLINE, Color32::from_rgb(0x2D, 0x30, 0x39));
        assert_eq!(colors::TEXT, Color32::from_rgb(0xF2, 0xF4, 0xF8));
        assert_eq!(colors::TEXT_SECONDARY, Color32::from_rgb(0x9E, 0xA4, 0xB0));
        assert_eq!(colors::TEXT_DISABLED, Color32::from_rgb(0x6E, 0x74, 0x80));
        assert_eq!(colors::ACCENT, Color32::from_rgb(0xE8, 0x9B, 0x2D));
        assert_eq!(colors::ACCENT_HOVER, Color32::from_rgb(0xF2, 0xAD, 0x47));
        assert_eq!(colors::ACCENT_PRESSED, Color32::from_rgb(0xC9, 0x82, 0x1E));
        assert_eq!(colors::TEXT_ON_ACCENT, Color32::from_rgb(0x0B, 0x0C, 0x0E));
        assert_eq!(colors::DESTRUCTIVE, Color32::from_rgb(0xD8, 0x3B, 0x31));
        assert_eq!(colors::CONNECTED, Color32::from_rgb(0x30, 0xD1, 0x58));
        assert_eq!(colors::WARNING, Color32::from_rgb(0xFF, 0x9F, 0x0A));
        assert_eq!(colors::ERROR, Color32::from_rgb(0xFF, 0x45, 0x3A));

        // Apple HIG WCAG contrast floors:
        assert!(contrast_ratio(colors::TEXT, colors::PAGE) >= 15.0);
        assert!(contrast_ratio(colors::TEXT, colors::RAISED) >= 14.0);
        assert!(contrast_ratio(colors::TEXT_SECONDARY, colors::PAGE) >= 7.0);
        assert!(contrast_ratio(colors::TEXT_SECONDARY, colors::RAISED) >= 6.0);
        assert!(contrast_ratio(colors::TEXT_ON_ACCENT, colors::ACCENT) >= 8.0);
        assert!(contrast_ratio(colors::TEXT_ON_DESTRUCTIVE, colors::DESTRUCTIVE) >= 4.5);
    }

    #[test]
    fn system_fonts_load_when_present_and_keep_fallback() {
        let fonts = build_font_definitions();
        let proportional = fonts
            .families
            .get(&FontFamily::Proportional)
            .expect("proportional family");
        assert!(!proportional.is_empty());
        if std::path::Path::new(FONT_FILES[0].1).is_file() {
            assert_eq!(proportional.first().map(String::as_str), Some("segoeui"));
            assert!(fonts.font_data.contains_key("segoeui"));
        }
        let monospace = fonts
            .families
            .get(&FontFamily::Monospace)
            .expect("monospace family");
        assert!(!monospace.is_empty());
        if std::path::Path::new(FONT_FILES[2].1).is_file() {
            assert_eq!(monospace.first().map(String::as_str), Some("consola"));
            assert!(fonts.font_data.contains_key("consola"));
        }
        let bold = fonts
            .families
            .get(&FontFamily::Name(BOLD_FAMILY_NAME.into()))
            .expect("bold family");
        assert!(!bold.is_empty());
        if std::path::Path::new(FONT_FILES[1].1).is_file() {
            assert_eq!(bold.first().map(String::as_str), Some("segoeuib"));
            assert!(fonts.font_data.contains_key("segoeuib"));
        }
    }

    #[test]
    fn apply_sets_studio_visuals_and_spacing() {
        let ctx = egui::Context::default();
        apply(&ctx);
        let style = ctx.global_style();
        assert_eq!(style.visuals.panel_fill, colors::PAGE);
        assert_eq!(style.visuals.window_fill, colors::RAISED);
        assert_eq!(style.visuals.selection.bg_fill, colors::ACTIVE);
        assert_eq!(style.spacing.item_spacing, Vec2::new(SPACE_2, SPACE_2));
        assert_eq!(
            style.text_styles.get(&TextStyle::Body),
            Some(&FontId::proportional(13.5))
        );
    }
}
