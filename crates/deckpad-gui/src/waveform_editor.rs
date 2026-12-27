//! Interactive Waveform Clip Editor: visual waveform canvas with draggable trim handles,
//! linear/cosine fade-in & fade-out envelope overlay, gain (dB), auto-normalize, and
//! preview/apply/save workflow.

use crate::theme::{self, ButtonKind, colors};
use deckpad_audio::{FadeCurve, db_to_linear, linear_to_db};
use deckpad_core::sound::{PlaybackMode, SoundEdit};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Pos2, Rect, RichText,
    Sense, Shape, Stroke, StrokeKind, Vec2,
};

/// Minimum allowed per-clip gain adjustment in dB.
pub const GAIN_MIN_DB: f32 = -24.0;
/// Maximum allowed per-clip gain adjustment in dB.
pub const GAIN_MAX_DB: f32 = 24.0;
/// Minimum peak target for auto-normalization in dBFS.
pub const NORMALIZE_TARGET_MIN_DB: f32 = -24.0;
/// Maximum peak target for auto-normalization in dBFS.
pub const NORMALIZE_TARGET_MAX_DB: f32 = 0.0;
/// Maximum fade-in / fade-out duration selectable via slider (ms).
pub const MAX_FADE_MS: f32 = 5000.0;
/// Hit radius (in logical pixels) around a trim handle on the waveform canvas.
const HANDLE_HIT_RADIUS: f32 = 12.0;

/// Which trim handle the user is currently dragging on the waveform canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimHandle {
    Start,
    End,
}

/// Actions emitted by [`WaveformEditorState::ui`] for the host application to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum WaveformEditorAction {
    /// Preview playback with the current draft edit.
    Preview(SoundEdit),
    /// Apply draft edits to in-memory state (and sync to daemon if connected).
    Apply(SoundEdit),
    /// Apply draft edits and persist the library to disk.
    Save(SoundEdit),
    /// Change playback mode from the editor bar.
    SetPlaybackMode(PlaybackMode),
    /// Close the clip editor.
    Close,
}

/// Read-only clip metadata passed into the waveform editor for rendering and normalization.
pub struct WaveformClipInfo<'a> {
    pub title: &'a str,
    pub duration_ms: u64,
    pub peaks: &'a [f32],
    pub peak_amplitude: Option<f32>,
    pub measured_lufs: Option<f64>,
    pub decoded_from_file: bool,
    pub playback_mode: PlaybackMode,
}

/// Clamp `(start_ms, end_ms)` into `0..=duration_ms` while preserving `start_ms <= end_ms`.
pub fn clamp_trim_range(start_ms: u64, end_ms: u64, duration_ms: u64) -> (u64, u64) {
    let start = start_ms.min(duration_ms);
    let end = end_ms.clamp(start, duration_ms);
    (start, end)
}

/// Convert an X pixel coordinate inside `[rect_left, rect_left + rect_width]` to milliseconds.
pub fn pixel_x_to_ms(x: f32, rect_left: f32, rect_width: f32, duration_ms: u64) -> u64 {
    if rect_width <= 0.0 || duration_ms == 0 {
        return 0;
    }
    let frac = ((x - rect_left) / rect_width).clamp(0.0, 1.0);
    (f64::from(frac) * duration_ms as f64).round() as u64
}

/// Convert a timestamp in milliseconds into an X pixel coordinate on the waveform canvas.
pub fn ms_to_pixel_x(ms: u64, rect_left: f32, rect_width: f32, duration_ms: u64) -> f32 {
    if duration_ms == 0 || rect_width <= 0.0 {
        return rect_left;
    }
    let frac = (ms.min(duration_ms) as f64 / duration_ms as f64) as f32;
    rect_left + rect_width * frac
}

/// Evaluate the normalized trim + fade envelope gain (`0.0..=1.0`) at clip fraction `frac`.
///
/// Outside `[start_frac, end_frac]` the gain is `0.0`. Inside the trimmed region, fade-in and
/// fade-out ramps are evaluated with `curve` (`Linear` or `Cosine`) and multiplied together
/// if they overlap, matching [`deckpad_audio::Envelope::gain_at`].
pub fn evaluate_envelope_at_frac(
    frac: f32,
    start_frac: f32,
    end_frac: f32,
    fade_in_frac: f32,
    fade_out_frac: f32,
    curve: FadeCurve,
) -> f32 {
    if end_frac <= start_frac || frac < start_frac || frac > end_frac {
        return 0.0;
    }
    let trimmed_span = end_frac - start_frac;
    let mut gain = 1.0_f32;
    let clamped_in = fade_in_frac.clamp(0.0, trimmed_span);
    if clamped_in > 0.0 && frac < start_frac + clamped_in {
        let progress = ((frac - start_frac) / clamped_in).clamp(0.0, 1.0);
        gain *= curve.factor(progress);
    }
    let clamped_out = fade_out_frac.clamp(0.0, trimmed_span);
    if clamped_out > 0.0 && frac > end_frac - clamped_out {
        let progress = ((end_frac - frac) / clamped_out).clamp(0.0, 1.0);
        gain *= curve.factor(progress);
    }
    gain.clamp(0.0, 1.0)
}

/// Compute the dB gain needed to peak-normalize a clip with `peak_amplitude` to `target_peak_db`.
///
/// Returns `0.0` for silent or non-finite inputs, and clamps the result to
/// `[GAIN_MIN_DB, GAIN_MAX_DB]`.
pub fn compute_auto_normalize_gain_db(peak_amplitude: f32, target_peak_db: f32) -> f32 {
    if !peak_amplitude.is_finite() || peak_amplitude <= 1e-6 || !target_peak_db.is_finite() {
        return 0.0;
    }
    let current_peak_db = linear_to_db(peak_amplitude);
    let target = target_peak_db.clamp(NORMALIZE_TARGET_MIN_DB, NORMALIZE_TARGET_MAX_DB);
    (target - current_peak_db).clamp(GAIN_MIN_DB, GAIN_MAX_DB)
}

/// Compute the dB gain needed to loudness-normalize a clip from `measured_lufs` to `target_lufs`.
pub fn compute_lufs_normalize_gain_db(measured_lufs: f64, target_lufs: f64) -> f32 {
    if !measured_lufs.is_finite() || measured_lufs <= -110.0 || !target_lufs.is_finite() {
        return 0.0;
    }
    ((target_lufs - measured_lufs) as f32).clamp(GAIN_MIN_DB, GAIN_MAX_DB)
}

/// Convert dB gain into a visual amplitude scale multiplier for waveform rendering.
pub fn gain_db_to_visual_scale(gain_db: f32) -> f32 {
    db_to_linear(gain_db.clamp(GAIN_MIN_DB, GAIN_MAX_DB)).clamp(0.05, 4.0)
}

/// Format milliseconds as `M:SS.t` or `SS.tt s` for trim readouts.
pub fn format_ms(ms: u64) -> String {
    let total_secs = ms as f64 / 1000.0;
    if total_secs >= 60.0 {
        let mins = (total_secs / 60.0).floor() as u64;
        let rem = total_secs - (mins * 60) as f64;
        format!("{mins}:{rem:05.2}")
    } else {
        format!("{total_secs:.2}s")
    }
}

/// Interactive state for the Waveform Clip Editor.
#[derive(Debug, Clone)]
pub struct WaveformEditorState {
    pub sound_index: Option<usize>,
    pub draft: SoundEdit,
    pub original: SoundEdit,
    pub fade_curve: FadeCurve,
    pub duration_ms: u64,
    pub normalize_target_db: f32,
    pub dragging_handle: Option<TrimHandle>,
}

impl Default for WaveformEditorState {
    fn default() -> Self {
        Self {
            sound_index: None,
            draft: SoundEdit::default(),
            original: SoundEdit::default(),
            fade_curve: FadeCurve::Linear,
            duration_ms: 1000,
            normalize_target_db: -1.0,
            dragging_handle: None,
        }
    }
}

impl WaveformEditorState {
    /// Load a sound's current [`SoundEdit`] into the editor.
    pub fn open(&mut self, sound_index: usize, edit: SoundEdit, duration_ms: u64) {
        let duration_ms = duration_ms.max(1);
        let mut normalized = edit;
        let (start, end) = clamp_trim_range(
            normalized.trim_start_ms.unwrap_or(0),
            normalized.trim_end_ms.unwrap_or(duration_ms),
            duration_ms,
        );
        if normalized.trim_start_ms.is_some() {
            normalized.trim_start_ms = Some(start);
        }
        if normalized.trim_end_ms.is_some() {
            normalized.trim_end_ms = Some(end);
        }
        normalized.gain_db = normalized.gain_db.clamp(GAIN_MIN_DB, GAIN_MAX_DB);
        self.normalize_target_db = normalized
            .normalize_target_db
            .unwrap_or(-1.0)
            .clamp(NORMALIZE_TARGET_MIN_DB, NORMALIZE_TARGET_MAX_DB);
        self.sound_index = Some(sound_index);
        self.duration_ms = duration_ms;
        self.original = normalized.clone();
        self.draft = normalized;
        self.dragging_handle = None;
    }

    /// Ensure the editor is synchronized to `sound_index` if opened from outside.
    pub fn ensure_synced(&mut self, sound_index: usize, edit: &SoundEdit, duration_ms: u64) {
        let duration_ms = duration_ms.max(1);
        if self.sound_index != Some(sound_index) {
            self.open(sound_index, edit.clone(), duration_ms);
        } else {
            self.duration_ms = duration_ms;
        }
    }

    /// Returns `true` when the draft differs from the last opened/applied edit.
    pub fn is_dirty(&self) -> bool {
        self.draft != self.original
    }

    /// Current clamped `(trim_start_ms, trim_end_ms)` within `0..=duration_ms`.
    pub fn trimmed_bounds_ms(&self) -> (u64, u64) {
        let start = self.draft.trim_start_ms.unwrap_or(0);
        let end = self.draft.trim_end_ms.unwrap_or(self.duration_ms);
        clamp_trim_range(start, end, self.duration_ms)
    }

    /// Trimmed clip length in milliseconds.
    pub fn trimmed_duration_ms(&self) -> u64 {
        let (start, end) = self.trimmed_bounds_ms();
        end.saturating_sub(start)
    }

    /// Update trim start (clamped to `0..=trim_end`).
    pub fn set_trim_start_ms(&mut self, start_ms: u64) {
        let (_, end) = self.trimmed_bounds_ms();
        let clamped = start_ms.min(end);
        self.draft.trim_start_ms = Some(clamped);
        self.draft.trim_end_ms = Some(end);
        self.clamp_fades_to_trim();
    }

    /// Update trim end (clamped to `trim_start..=duration_ms`).
    pub fn set_trim_end_ms(&mut self, end_ms: u64) {
        let (start, _) = self.trimmed_bounds_ms();
        let clamped = end_ms.clamp(start, self.duration_ms);
        self.draft.trim_start_ms = Some(start);
        self.draft.trim_end_ms = Some(clamped);
        self.clamp_fades_to_trim();
    }

    /// Update fade-in duration (clamped to the trimmed clip duration).
    pub fn set_fade_in_ms(&mut self, fade_ms: u32) {
        let max_fade = u32::try_from(self.trimmed_duration_ms()).unwrap_or(u32::MAX);
        self.draft.fade_in_ms = fade_ms.min(max_fade);
    }

    /// Update fade-out duration (clamped to the trimmed clip duration).
    pub fn set_fade_out_ms(&mut self, fade_ms: u32) {
        let max_fade = u32::try_from(self.trimmed_duration_ms()).unwrap_or(u32::MAX);
        self.draft.fade_out_ms = fade_ms.min(max_fade);
    }

    fn clamp_fades_to_trim(&mut self) {
        let max_fade = u32::try_from(self.trimmed_duration_ms()).unwrap_or(u32::MAX);
        self.draft.fade_in_ms = self.draft.fade_in_ms.min(max_fade);
        self.draft.fade_out_ms = self.draft.fade_out_ms.min(max_fade);
    }

    /// Update gain in dB, clamped to `[GAIN_MIN_DB, GAIN_MAX_DB]`.
    pub fn set_gain_db(&mut self, gain_db: f32) {
        self.draft.gain_db = gain_db.clamp(GAIN_MIN_DB, GAIN_MAX_DB);
    }

    /// Run one-click auto-normalization: sets `normalize_target_db` and updates `gain_db`
    /// from the decoded peak amplitude (or falls back to LUFS if peak is unavailable).
    pub fn apply_auto_normalize(
        &mut self,
        peak_amplitude: Option<f32>,
        measured_lufs: Option<f64>,
    ) -> f32 {
        let target = self
            .normalize_target_db
            .clamp(NORMALIZE_TARGET_MIN_DB, NORMALIZE_TARGET_MAX_DB);
        self.draft.normalize_target_db = Some(target);
        let computed = if let Some(peak) = peak_amplitude {
            compute_auto_normalize_gain_db(peak, target)
        } else if let Some(lufs) = measured_lufs {
            compute_lufs_normalize_gain_db(lufs, f64::from(target) - 13.0)
        } else {
            0.0
        };
        // Round to 0.1 dB for clean display.
        let rounded = (computed * 10.0).round() / 10.0;
        self.set_gain_db(rounded);
        self.draft.gain_db
    }

    /// Reset all draft edits back to default (untrimmed, 0 dB gain, no fades).
    pub fn reset(&mut self) {
        self.draft = SoundEdit::default();
        self.fade_curve = FadeCurve::Linear;
        self.normalize_target_db = -1.0;
        self.dragging_handle = None;
    }

    /// Record that the current draft has been applied/saved.
    pub fn mark_applied(&mut self) {
        self.original = self.draft.clone();
    }

    /// Render the interactive Waveform Clip Editor into `ui`.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        info: &WaveformClipInfo<'_>,
    ) -> Option<WaveformEditorAction> {
        self.duration_ms = info.duration_ms.max(1);
        let mut action: Option<WaveformEditorAction> = None;

        // ---- Header bar ----
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new("Waveform Clip Editor")
                    .font(theme::bold_font(14.0))
                    .color(colors::TEXT),
            );
            ui.add_sized(
                [180.0, 22.0],
                egui::Label::new(RichText::new(info.title).color(colors::TEXT)).truncate(),
            );
            let (trim_start, trim_end) = self.trimmed_bounds_ms();
            let trimmed_ms = trim_end.saturating_sub(trim_start);
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    format_ms(trimmed_ms),
                    format_ms(self.duration_ms)
                ))
                .monospace()
                .small()
                .color(colors::TEXT_SECONDARY),
            );
            if let Some(lufs) = info.measured_lufs {
                ui.label(
                    RichText::new(format!(
                        "{:.1} LUFS · {:.1} dB Soundpad",
                        lufs,
                        deckpad_audio::lufs_to_soundpad_db(lufs)
                    ))
                    .monospace()
                    .small()
                    .color(colors::TEXT_SECONDARY),
                );
            } else if !info.decoded_from_file {
                ui.label(
                    RichText::new("Waveform preview (audio file not on disk)")
                        .small()
                        .color(colors::TEXT_SECONDARY),
                );
            }
            if self.is_dirty() {
                ui.label(
                    RichText::new("• Unsaved")
                        .small()
                        .color(colors::ACCENT),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if theme::button(ui, "Close", ButtonKind::Ghost, true).clicked() {
                    action = Some(WaveformEditorAction::Close);
                }
                if theme::button(ui, "Save", ButtonKind::Primary, true).clicked() {
                    self.mark_applied();
                    action = Some(WaveformEditorAction::Save(self.draft.clone()));
                }
                if theme::button(ui, "Apply", ButtonKind::Secondary, self.is_dirty()).clicked() {
                    self.mark_applied();
                    action = Some(WaveformEditorAction::Apply(self.draft.clone()));
                }
                if theme::button(ui, "Preview", ButtonKind::Secondary, true).clicked() {
                    action = Some(WaveformEditorAction::Preview(self.draft.clone()));
                }
            });
        });

        ui.add_space(8.0);

        // ---- Interactive waveform canvas with draggable trim handles & envelope overlay ----
        self.ui_waveform_canvas(ui, info.peaks);

        ui.add_space(8.0);

        // ---- Controls grid ----
        let duration_f = self.duration_ms as f32;
        let max_fade_f = (self.trimmed_duration_ms() as f32).clamp(1.0, MAX_FADE_MS);

        egui::Grid::new("waveform_editor_controls")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                // Row 1: Trim start / end
                ui.label(RichText::new("Trim").color(colors::TEXT_SECONDARY));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (cur_start, cur_end) = self.trimmed_bounds_ms();
                    let mut start_f = cur_start as f32;
                    let mut end_f = cur_end as f32;
                    if theme::slider(ui, &mut start_f, 0.0..=duration_f, 120.0).changed() {
                        self.set_trim_start_ms(start_f.round() as u64);
                    }
                    ui.label(
                        RichText::new(format!("In {}", format_ms(self.trimmed_bounds_ms().0)))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::slider(ui, &mut end_f, 0.0..=duration_f, 120.0).changed() {
                        self.set_trim_end_ms(end_f.round() as u64);
                    }
                    ui.label(
                        RichText::new(format!("Out {}", format_ms(self.trimmed_bounds_ms().1)))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::button(ui, "Reset", ButtonKind::Ghost, true).clicked() {
                        self.reset();
                    }
                });
                ui.end_row();

                // Row 2: Fade-in / fade-out + curve selector
                ui.label(RichText::new("Fades").color(colors::TEXT_SECONDARY));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut fade_in = self.draft.fade_in_ms as f32;
                    let mut fade_out = self.draft.fade_out_ms as f32;
                    if theme::slider(ui, &mut fade_in, 0.0..=max_fade_f, 100.0).changed() {
                        self.set_fade_in_ms(fade_in.round() as u32);
                    }
                    ui.label(
                        RichText::new(format!("{} ms in", self.draft.fade_in_ms))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::slider(ui, &mut fade_out, 0.0..=max_fade_f, 100.0).changed() {
                        self.set_fade_out_ms(fade_out.round() as u32);
                    }
                    ui.label(
                        RichText::new(format!("{} ms out", self.draft.fade_out_ms))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::choice_button(ui, "Linear", self.fade_curve == FadeCurve::Linear)
                        .clicked()
                    {
                        self.fade_curve = FadeCurve::Linear;
                    }
                    if theme::choice_button(ui, "Cosine", self.fade_curve == FadeCurve::Cosine)
                        .clicked()
                    {
                        self.fade_curve = FadeCurve::Cosine;
                    }
                });
                ui.end_row();

                // Row 3: Gain (dB) + Auto-Normalize
                ui.label(RichText::new("Gain & Norm").color(colors::TEXT_SECONDARY));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut gain = self.draft.gain_db;
                    if theme::slider(ui, &mut gain, GAIN_MIN_DB..=GAIN_MAX_DB, 110.0).changed() {
                        self.set_gain_db((gain * 10.0).round() / 10.0);
                    }
                    ui.label(
                        RichText::new(format!("{:+.1} dB", self.draft.gain_db))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::button(ui, "Auto-Normalize", ButtonKind::Secondary, true).clicked() {
                        self.apply_auto_normalize(info.peak_amplitude, info.measured_lufs);
                    }
                    let mut target = self.normalize_target_db;
                    if theme::slider(
                        ui,
                        &mut target,
                        NORMALIZE_TARGET_MIN_DB..=NORMALIZE_TARGET_MAX_DB,
                        84.0,
                    )
                    .changed()
                    {
                        self.normalize_target_db = (target * 10.0).round() / 10.0;
                        if self.draft.normalize_target_db.is_some() {
                            self.draft.normalize_target_db = Some(self.normalize_target_db);
                        }
                    }
                    ui.label(
                        RichText::new(format!("{:.1} dB target", self.normalize_target_db))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                });
                ui.end_row();

                // Row 4: Playback mode
                ui.label(RichText::new("Playback").color(colors::TEXT_SECONDARY));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for mode in [
                        PlaybackMode::StopPrevious,
                        PlaybackMode::Overlap,
                        PlaybackMode::Loop,
                        PlaybackMode::Queue,
                    ] {
                        let label = match mode {
                            PlaybackMode::StopPrevious => "Stop Previous",
                            PlaybackMode::Overlap => "Overlap",
                            PlaybackMode::Loop => "Loop",
                            PlaybackMode::Queue => "Queue",
                        };
                        if theme::choice_button(ui, label, info.playback_mode == mode).clicked()
                            && info.playback_mode != mode
                        {
                            action = Some(WaveformEditorAction::SetPlaybackMode(mode));
                        }
                    }
                });
                ui.end_row();
            });

        action
    }

    fn ui_waveform_canvas(&mut self, ui: &mut egui::Ui, peaks: &[f32]) {
        let width = ui.available_width().max(180.0);
        let canvas_height = 96.0;
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(width, canvas_height), Sense::click_and_drag());
        let inner = rect.shrink2(Vec2::new(8.0, 12.0));

        let (trim_start, trim_end) = self.trimmed_bounds_ms();
        let start_x = ms_to_pixel_x(trim_start, inner.left(), inner.width(), self.duration_ms);
        let end_x = ms_to_pixel_x(trim_end, inner.left(), inner.width(), self.duration_ms);

        // ---- Interactive handle hit-testing & dragging ----
        if response.drag_started()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let dist_start = (pos.x - start_x).abs();
            let dist_end = (pos.x - end_x).abs();
            if dist_start <= HANDLE_HIT_RADIUS && dist_start <= dist_end {
                self.dragging_handle = Some(TrimHandle::Start);
            } else if dist_end <= HANDLE_HIT_RADIUS {
                self.dragging_handle = Some(TrimHandle::End);
            } else {
                // Dragging closer to start or end grabs that handle directly.
                self.dragging_handle = if dist_start <= dist_end {
                    Some(TrimHandle::Start)
                } else {
                    Some(TrimHandle::End)
                };
            }
        }
        if response.dragged()
            && let Some(handle) = self.dragging_handle
            && let Some(pos) = response.interact_pointer_pos()
        {
            let ms = pixel_x_to_ms(pos.x, inner.left(), inner.width(), self.duration_ms);
            match handle {
                TrimHandle::Start => self.set_trim_start_ms(ms),
                TrimHandle::End => self.set_trim_end_ms(ms),
            }
        }
        if response.drag_stopped() {
            self.dragging_handle = None;
        }

        let hover_handle = response.hover_pos().and_then(|pos| {
            let dist_start = (pos.x - start_x).abs();
            let dist_end = (pos.x - end_x).abs();
            if dist_start <= HANDLE_HIT_RADIUS && dist_start <= dist_end {
                Some(TrimHandle::Start)
            } else if dist_end <= HANDLE_HIT_RADIUS {
                Some(TrimHandle::End)
            } else {
                None
            }
        });
        if self.dragging_handle.is_some() || hover_handle.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }

        // Recompute bounds after any drag update this frame.
        let (trim_start, trim_end) = self.trimmed_bounds_ms();
        let duration_f = self.duration_ms.max(1) as f32;
        let start_frac = trim_start as f32 / duration_f;
        let end_frac = trim_end as f32 / duration_f;
        let fade_in_frac = self.draft.fade_in_ms as f32 / duration_f;
        let fade_out_frac = self.draft.fade_out_ms as f32 / duration_f;
        let start_x = ms_to_pixel_x(trim_start, inner.left(), inner.width(), self.duration_ms);
        let end_x = ms_to_pixel_x(trim_end, inner.left(), inner.width(), self.duration_ms);
        let visual_gain = gain_db_to_visual_scale(self.draft.gain_db);

        let painter = ui.painter();
        // Canvas background & border
        painter.rect_filled(rect, CornerRadius::same(theme::RADIUS), colors::PAGE);
        painter.rect_stroke(
            rect,
            CornerRadius::same(theme::RADIUS),
            Stroke::new(1.0, colors::HAIRLINE),
            StrokeKind::Inside,
        );

        // Dimmed trimmed-out regions
        if start_x > inner.left() {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(inner.left(), inner.top()),
                    Pos2::new(start_x, inner.bottom()),
                ),
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(0x0C, 0x0D, 0x0F, 140),
            );
        }
        if end_x < inner.right() {
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(end_x, inner.top()),
                    Pos2::new(inner.right(), inner.bottom()),
                ),
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(0x0C, 0x0D, 0x0F, 140),
            );
        }

        // Center zero-crossing line
        let mid_y = inner.center().y;
        painter.hline(inner.x_range(), mid_y, Stroke::new(1.0, colors::HAIRLINE));

        // Waveform bars
        let bar_count = peaks.len().max(1) as f32;
        let bar_w = (inner.width() / bar_count).max(1.0);
        let half_h = inner.height() * 0.46;
        for (bar_index, &peak) in peaks.iter().enumerate() {
            let frac = (bar_index as f32 + 0.5) / bar_count;
            let in_trim = frac >= start_frac && frac <= end_frac;
            let env = if in_trim {
                evaluate_envelope_at_frac(
                    frac,
                    start_frac,
                    end_frac,
                    fade_in_frac,
                    fade_out_frac,
                    self.fade_curve,
                )
            } else {
                1.0
            };
            let scaled = (peak * visual_gain * env).clamp(0.0, 1.0);
            let amp = (scaled * half_h).max(1.0);
            let x = inner.left() + bar_index as f32 * bar_w;
            let bar = Rect::from_min_max(
                Pos2::new(x, mid_y - amp),
                Pos2::new(x + (bar_w - 1.0).max(1.0), mid_y + amp),
            );
            let color = if !in_trim {
                colors::INTERACTIVE
            } else if peak * visual_gain * env > 1.0 {
                colors::WARNING
            } else {
                colors::TEXT
            };
            painter.rect_filled(bar, CornerRadius::same(1), color);
        }

        // Visual fade envelope curve overlay (top half of waveform)
        if end_x > start_x + 1.0 {
            let samples = 64usize;
            let mut points = Vec::with_capacity(samples + 1);
            for i in 0..=samples {
                let t = i as f32 / samples as f32;
                let frac = start_frac + t * (end_frac - start_frac);
                let env = evaluate_envelope_at_frac(
                    frac,
                    start_frac,
                    end_frac,
                    fade_in_frac,
                    fade_out_frac,
                    self.fade_curve,
                );
                let x = start_x + t * (end_x - start_x);
                let y = inner.bottom() - env * inner.height();
                points.push(Pos2::new(x, y));
            }
            painter.add(Shape::line(
                points,
                Stroke::new(
                    1.5,
                    Color32::from_rgba_unmultiplied(
                        colors::ACCENT.r(),
                        colors::ACCENT.g(),
                        colors::ACCENT.b(),
                        200,
                    ),
                ),
            ));
        }

        // Draggable trim start & end handles
        for (handle, x, tag) in [
            (TrimHandle::Start, start_x, "IN"),
            (TrimHandle::End, end_x, "OUT"),
        ] {
            let active = self.dragging_handle == Some(handle) || hover_handle == Some(handle);
            let handle_color = if active {
                colors::ACCENT
            } else {
                colors::TEXT_SECONDARY
            };
            painter.line_segment(
                [Pos2::new(x, rect.top() + 2.0), Pos2::new(x, rect.bottom() - 2.0)],
                Stroke::new(if active { 2.0 } else { 1.5 }, handle_color),
            );
            let tab_w = 24.0;
            let tab_h = 13.0;
            let tab_x = match handle {
                TrimHandle::Start => x.min(rect.right() - tab_w),
                TrimHandle::End => (x - tab_w).max(rect.left()),
            };
            let tab_rect = Rect::from_min_size(Pos2::new(tab_x, rect.top() + 1.0), Vec2::new(tab_w, tab_h));
            painter.rect_filled(tab_rect, CornerRadius::same(3), handle_color);
            painter.text(
                tab_rect.center(),
                Align2::CENTER_CENTER,
                tag,
                FontId::proportional(8.5),
                colors::TEXT_ON_ACCENT,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_clamping_keeps_bounds_ordered_and_within_duration() {
        assert_eq!(clamp_trim_range(200, 800, 1000), (200, 800));
        assert_eq!(clamp_trim_range(900, 300, 1000), (900, 900));
        assert_eq!(clamp_trim_range(1500, 2000, 1000), (1000, 1000));
        assert_eq!(clamp_trim_range(0, 5000, 1000), (0, 1000));
        assert_eq!(clamp_trim_range(0, 0, 0), (0, 0));
    }

    #[test]
    fn pixel_and_ms_conversions_round_trip() {
        let ms = pixel_x_to_ms(150.0, 100.0, 200.0, 4000);
        assert_eq!(ms, 1000);
        let x = ms_to_pixel_x(ms, 100.0, 200.0, 4000);
        assert!((x - 150.0).abs() < 1e-3);

        // Out-of-bounds pixels clamp cleanly.
        assert_eq!(pixel_x_to_ms(50.0, 100.0, 200.0, 4000), 0);
        assert_eq!(pixel_x_to_ms(400.0, 100.0, 200.0, 4000), 4000);
        assert_eq!(pixel_x_to_ms(150.0, 100.0, 0.0, 4000), 0);
    }

    #[test]
    fn linear_and_cosine_envelope_evaluation_matches_curves() {
        // Outside trim region -> 0.0
        assert_eq!(
            evaluate_envelope_at_frac(0.05, 0.1, 0.9, 0.2, 0.2, FadeCurve::Linear),
            0.0
        );
        assert_eq!(
            evaluate_envelope_at_frac(0.95, 0.1, 0.9, 0.2, 0.2, FadeCurve::Linear),
            0.0
        );

        // Midpoint of linear fade-in: start=0.1, fade_in=0.2 -> at frac=0.2 progress=0.5 -> 0.5
        let lin_mid = evaluate_envelope_at_frac(0.2, 0.1, 0.9, 0.2, 0.2, FadeCurve::Linear);
        assert!((lin_mid - 0.5).abs() < 1e-5);

        // Flat sustain in the middle
        let sustain = evaluate_envelope_at_frac(0.5, 0.1, 0.9, 0.2, 0.2, FadeCurve::Linear);
        assert!((sustain - 1.0).abs() < 1e-5);

        // Quarter into cosine fade-in: 0.5 * (1 - cos(pi/4))
        let cos_quarter = evaluate_envelope_at_frac(0.15, 0.1, 0.9, 0.2, 0.2, FadeCurve::Cosine);
        let expected_quarter = 0.5 * (1.0 - (std::f32::consts::PI / 4.0).cos());
        assert!((cos_quarter - expected_quarter).abs() < 1e-5);

        // Midpoint of cosine fade-out: 0.5
        let cos_out_mid = evaluate_envelope_at_frac(0.8, 0.1, 0.9, 0.2, 0.2, FadeCurve::Cosine);
        assert!((cos_out_mid - 0.5).abs() < 1e-5);
    }

    #[test]
    fn auto_normalize_gain_calculation_handles_peaks_lufs_and_silence() {
        // Peak at 0.5 (-6.02 dBFS) normalized to -1.0 dBFS -> +5.02 dB
        let gain = compute_auto_normalize_gain_db(0.5, -1.0);
        assert!((gain - 5.0206).abs() < 0.05, "gain = {gain}");

        // Already at full scale (1.0 = 0 dBFS) normalized to -3.0 dBFS -> -3.0 dB
        let atten = compute_auto_normalize_gain_db(1.0, -3.0);
        assert!((atten - (-3.0)).abs() < 1e-4, "atten = {atten}");

        // Silence returns 0.0 dB rather than infinity
        assert_eq!(compute_auto_normalize_gain_db(0.0, -1.0), 0.0);
        assert_eq!(compute_auto_normalize_gain_db(f32::NAN, -1.0), 0.0);

        // Extreme quiet peak clamps to GAIN_MAX_DB (+24 dB)
        let clamped = compute_auto_normalize_gain_db(0.001, 0.0);
        assert_eq!(clamped, GAIN_MAX_DB);

        // LUFS calculation clamps cleanly
        assert!((compute_lufs_normalize_gain_db(-24.0, -14.0) - 10.0).abs() < 1e-4);
        assert_eq!(compute_lufs_normalize_gain_db(-120.0, -14.0), 0.0);
    }

    #[test]
    fn editor_state_clamps_trim_fades_and_tracks_dirty() {
        let mut editor = WaveformEditorState::default();
        editor.open(2, SoundEdit::default(), 2000);
        assert!(!editor.is_dirty());
        assert_eq!(editor.trimmed_bounds_ms(), (0, 2000));

        editor.set_trim_start_ms(500);
        editor.set_trim_end_ms(1500);
        assert_eq!(editor.trimmed_bounds_ms(), (500, 1500));
        assert_eq!(editor.trimmed_duration_ms(), 1000);
        assert!(editor.is_dirty());

        // Fade-in larger than trimmed length clamps to 1000 ms.
        editor.set_fade_in_ms(1500);
        assert_eq!(editor.draft.fade_in_ms, 1000);

        // Shrinking trim further clamps existing fades.
        editor.set_trim_end_ms(900);
        assert_eq!(editor.trimmed_duration_ms(), 400);
        assert_eq!(editor.draft.fade_in_ms, 400);

        // Auto-normalize updates target and gain_db.
        let applied_gain = editor.apply_auto_normalize(Some(0.25), None);
        assert!((applied_gain - 11.0).abs() < 0.2, "applied_gain = {applied_gain}");
        assert_eq!(editor.draft.normalize_target_db, Some(-1.0));

        editor.mark_applied();
        assert!(!editor.is_dirty());

        editor.reset();
        assert_eq!(editor.draft, SoundEdit::default());
        assert_eq!(editor.fade_curve, FadeCurve::Linear);
    }
}
