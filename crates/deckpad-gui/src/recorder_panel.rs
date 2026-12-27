//! Built-in Recorder UI panel: capture source selector (Microphone / Speakers / Both),
//! live peak level meter, elapsed recording timer, Start/Stop controls, clip naming,
//! and save-to-library workflow with graceful fallback when daemon capture is unavailable.

use crate::theme::{self, ButtonKind, colors};
use deckpad_audio::linear_to_db;
use deckpad_core::ipc::{CaptureSource, RecordingStatus};
use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Peak-hold decay per UI update tick.
const PEAK_HOLD_DECAY: f32 = 0.015;
/// Smoothing factor for live meter bar.
const METER_SMOOTHING: f32 = 0.45;

/// Lifecycle state of the recorder UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RecorderPhase {
    #[default]
    Idle,
    Recording {
        started_at: Instant,
        via_daemon: bool,
    },
    Recorded {
        duration: Duration,
        output_path: PathBuf,
        via_daemon: bool,
    },
}

/// Actions emitted by [`RecorderPanelState::ui`] for [`crate::app::DeckPadApp`] to handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecorderUiAction {
    Start {
        source: CaptureSource,
        output_path: PathBuf,
    },
    Stop,
    SaveToLibrary {
        title: String,
        path: PathBuf,
        duration: Duration,
    },
    Discard,
    Close,
}

/// Human-readable label for each [`CaptureSource`].
pub fn capture_source_label(source: CaptureSource) -> &'static str {
    match source {
        CaptureSource::Microphone => "Microphone",
        CaptureSource::Speakers => "Speakers",
        CaptureSource::Both => "Both",
    }
}

/// Format an elapsed recording duration as `MM:SS.t` (tenths of a second).
pub fn format_elapsed(duration: Duration) -> String {
    let total_tenths = duration.as_millis() / 100;
    let tenths = total_tenths % 10;
    let total_secs = total_tenths / 10;
    let secs = total_secs % 60;
    let mins = total_secs / 60;
    format!("{mins:02}:{secs:02}.{tenths}")
}

/// Sanitize a user-entered clip name into a safe filename stem (no extension).
pub fn sanitize_clip_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        "recording".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Write a minimal valid 16-bit mono 48 kHz silent WAV file as a clean fallback when
/// recording in standalone/preview mode without a live daemon capture backend.
pub fn write_fallback_wav(path: &Path, duration: Duration) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let sample_rate: u32 = 48_000;
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let secs = duration.as_secs_f64().clamp(0.1, 30.0);
    let num_samples = (secs * f64::from(sample_rate)).round() as u32;
    let data_bytes = num_samples * u32::from(channels) * u32::from(bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    out.resize(44 + data_bytes as usize, 0u8);
    std::fs::write(path, out)
}

/// Complete state of the Recorder UI panel.
#[derive(Debug, Clone)]
pub struct RecorderPanelState {
    pub open: bool,
    pub phase: RecorderPhase,
    pub source: CaptureSource,
    pub clip_name: String,
    pub peak_level: f32,
    pub peak_hold: f32,
    pub status_message: String,
    pub recording_counter: u32,
    pub recordings_dir_override: Option<PathBuf>,
    pending_output_path: Option<PathBuf>,
}

impl Default for RecorderPanelState {
    fn default() -> Self {
        Self {
            open: false,
            phase: RecorderPhase::Idle,
            source: CaptureSource::Microphone,
            clip_name: "Recording 1".to_string(),
            peak_level: 0.0,
            peak_hold: 0.0,
            status_message: String::new(),
            recording_counter: 1,
            recordings_dir_override: None,
            pending_output_path: None,
        }
    }
}

impl RecorderPanelState {
    pub fn is_recording(&self) -> bool {
        matches!(self.phase, RecorderPhase::Recording { .. })
    }

    pub fn is_recorded(&self) -> bool {
        matches!(self.phase, RecorderPhase::Recorded { .. })
    }

    pub fn open_panel(&mut self) {
        self.open = true;
        if self.clip_name.trim().is_empty() {
            self.clip_name = format!("Recording {}", self.recording_counter);
        }
    }

    pub fn close_panel(&mut self) {
        self.open = false;
    }

    /// Directory where new recordings are saved.
    pub fn recordings_dir(&self) -> PathBuf {
        if let Some(dir) = &self.recordings_dir_override {
            return dir.clone();
        }
        deckpad_core::config::default_config_path()
            .and_then(|p| p.parent().map(|dir| dir.join("recordings")))
            .unwrap_or_else(|| std::env::temp_dir().join("deckpad-recordings"))
    }

    /// Build the target `.wav` path for the current `clip_name`.
    pub fn target_output_path(&self) -> PathBuf {
        let stem = sanitize_clip_filename(&self.clip_name);
        self.recordings_dir().join(format!("{stem}.wav"))
    }

    /// Transition into `Recording` state.
    pub fn begin_recording(&mut self, now: Instant, output_path: PathBuf, via_daemon: bool) {
        self.pending_output_path = Some(output_path);
        self.phase = RecorderPhase::Recording {
            started_at: now,
            via_daemon,
        };
        self.peak_level = 0.0;
        self.peak_hold = 0.0;
        self.status_message = if via_daemon {
            format!("Recording from {}...", capture_source_label(self.source))
        } else {
            format!(
                "Recording ({}, local preview — daemon capture unavailable)",
                capture_source_label(self.source)
            )
        };
    }

    /// Transition from `Recording` into `Recorded`, returning the captured duration.
    pub fn finish_recording(
        &mut self,
        now: Instant,
        daemon_output_path: Option<PathBuf>,
    ) -> Option<Duration> {
        let (started_at, via_daemon) = match self.phase {
            RecorderPhase::Recording {
                started_at,
                via_daemon,
            } => (started_at, via_daemon),
            _ => return None,
        };
        let duration = now.saturating_duration_since(started_at);
        let output_path = daemon_output_path
            .or_else(|| self.pending_output_path.take())
            .unwrap_or_else(|| self.target_output_path());
        self.phase = RecorderPhase::Recorded {
            duration,
            output_path,
            via_daemon,
        };
        self.peak_level = 0.0;
        self.status_message = format!(
            "Captured {} — name the clip and click Save to Library.",
            format_elapsed(duration)
        );
        Some(duration)
    }

    /// Update live peak level meter and decaying peak hold.
    pub fn update_meter(&mut self, raw_peak: f32) {
        let clamped = if raw_peak.is_finite() {
            raw_peak.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.peak_level += (clamped - self.peak_level) * METER_SMOOTHING;
        if self.peak_level < 0.001 {
            self.peak_level = 0.0;
        }
        if clamped >= self.peak_hold {
            self.peak_hold = clamped;
        } else {
            self.peak_hold = (self.peak_hold - PEAK_HOLD_DECAY).max(self.peak_level);
        }
    }

    /// Synchronize live meter/state from a daemon [`RecordingStatus`] response.
    pub fn apply_daemon_status(&mut self, status: &RecordingStatus, now: Instant) {
        if let Some(source) = status.source {
            self.source = source;
        }
        self.update_meter(status.peak_linear);
        if status.is_recording && !self.is_recording() {
            let started_at = now
                .checked_sub(Duration::from_millis(status.position_ms))
                .unwrap_or(now);
            self.phase = RecorderPhase::Recording {
                started_at,
                via_daemon: true,
            };
        }
    }

    /// Advance local meter animation when recording in standalone fallback mode.
    pub fn tick_local_meter(&mut self, now: Instant) {
        if let RecorderPhase::Recording {
            started_at,
            via_daemon: false,
        } = self.phase
        {
            let t = now.saturating_duration_since(started_at).as_secs_f32();
            let simulated = (0.28 + 0.22 * (t * 6.5).sin().abs() + 0.12 * (t * 17.3).cos().abs())
                .clamp(0.0, 0.95);
            self.update_meter(simulated);
        } else if !self.is_recording() && (self.peak_level > 0.0 || self.peak_hold > 0.0) {
            self.update_meter(0.0);
        }
    }

    /// Elapsed duration of the active or most recently captured recording.
    pub fn elapsed_at(&self, now: Instant) -> Duration {
        match &self.phase {
            RecorderPhase::Idle => Duration::ZERO,
            RecorderPhase::Recording { started_at, .. } => now.saturating_duration_since(*started_at),
            RecorderPhase::Recorded { duration, .. } => *duration,
        }
    }

    /// Current peak level in dBFS.
    pub fn peak_db(&self) -> f32 {
        linear_to_db(self.peak_level)
    }

    /// Reset to `Idle` after saving a clip and advance the default clip name.
    pub fn mark_saved(&mut self, saved_title: &str) {
        self.phase = RecorderPhase::Idle;
        self.pending_output_path = None;
        self.peak_level = 0.0;
        self.peak_hold = 0.0;
        self.recording_counter = self.recording_counter.saturating_add(1);
        self.clip_name = format!("Recording {}", self.recording_counter);
        self.status_message = format!("Saved '{saved_title}' to sound library.");
    }

    /// Discard the captured clip and return to `Idle`.
    pub fn discard(&mut self) {
        self.phase = RecorderPhase::Idle;
        self.pending_output_path = None;
        self.peak_level = 0.0;
        self.peak_hold = 0.0;
        self.status_message = "Recording discarded.".to_string();
    }

    /// Render the Recorder UI modal window when `self.open` is true.
    pub fn ui(&mut self, ctx: &egui::Context, now: Instant) -> Option<RecorderUiAction> {
        if !self.open {
            return None;
        }
        let mut action: Option<RecorderUiAction> = None;
        let recording = self.is_recording();
        let recorded = self.is_recorded();

        egui::Modal::new(egui::Id::unique("recorder_panel_modal")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Audio Recorder")
                        .font(theme::bold_font(15.0))
                        .color(colors::TEXT),
                );
                if recording {
                    ui.label(
                        RichText::new("● REC")
                            .font(theme::bold_font(12.5))
                            .color(colors::ERROR),
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, "Close", ButtonKind::Ghost, !recording).clicked() {
                        action = Some(RecorderUiAction::Close);
                    }
                });
            });
            ui.add_space(10.0);

            // Capture source selector
            ui.label(RichText::new("Capture source").color(colors::TEXT_SECONDARY));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for source in [
                    CaptureSource::Microphone,
                    CaptureSource::Speakers,
                    CaptureSource::Both,
                ] {
                    let selected = self.source == source;
                    let resp = theme::choice_button(ui, capture_source_label(source), selected);
                    if !recording && resp.clicked() {
                        self.source = source;
                    }
                }
            });
            ui.add_space(12.0);

            // Live peak level meter + elapsed timer
            ui.horizontal(|ui| {
                ui.label(RichText::new("Input level").color(colors::TEXT_SECONDARY));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let elapsed = format_elapsed(self.elapsed_at(now));
                    ui.label(
                        RichText::new(elapsed)
                            .monospace()
                            .font(theme::bold_font(16.0))
                            .color(if recording {
                                colors::ACCENT
                            } else {
                                colors::TEXT
                            }),
                    );
                });
            });
            ui.add_space(4.0);
            self.ui_peak_meter(ui);
            ui.add_space(12.0);

            // Clip name input
            ui.label(RichText::new("Clip name").color(colors::TEXT_SECONDARY));
            ui.add_space(4.0);
            let input_w = (ui.available_width() - 2.0).max(160.0);
            theme::text_input(ui, &mut self.clip_name, "Enter clip name", input_w);
            ui.add_space(12.0);

            // Action buttons
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if recording {
                    if theme::button(ui, "Stop Recording", ButtonKind::Primary, true).clicked() {
                        action = Some(RecorderUiAction::Stop);
                    }
                } else {
                    let start_label = if recorded {
                        "Record Again"
                    } else {
                        "Start Recording"
                    };
                    if theme::button(ui, start_label, ButtonKind::Primary, true).clicked() {
                        let path = self.target_output_path();
                        action = Some(RecorderUiAction::Start {
                            source: self.source,
                            output_path: path,
                        });
                    }
                }

                if let RecorderPhase::Recorded {
                    duration,
                    output_path,
                    ..
                } = &self.phase
                {
                    let can_save = !self.clip_name.trim().is_empty();
                    if theme::button(ui, "Save to Library", ButtonKind::Secondary, can_save)
                        .clicked()
                    {
                        action = Some(RecorderUiAction::SaveToLibrary {
                            title: self.clip_name.trim().to_string(),
                            path: output_path.clone(),
                            duration: *duration,
                        });
                    }
                    if theme::button(ui, "Discard", ButtonKind::Ghost, true).clicked() {
                        action = Some(RecorderUiAction::Discard);
                    }
                }
            });

            if !self.status_message.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(&self.status_message)
                        .small()
                        .color(colors::TEXT_SECONDARY),
                );
            }
        });

        action
    }

    fn ui_peak_meter(&self, ui: &mut egui::Ui) {
        let width = ui.available_width().max(180.0);
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(4), colors::PAGE);
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, colors::HAIRLINE),
            StrokeKind::Inside,
        );
        let inner = rect.shrink2(Vec2::new(3.0, 3.0));
        let level = self.peak_level.clamp(0.0, 1.0);
        if level > 0.0 {
            let fill_color = if level > 0.92 {
                colors::ERROR
            } else if level > 0.72 {
                colors::ACCENT
            } else {
                colors::CONNECTED
            };
            let fill_rect = Rect::from_min_size(
                inner.min,
                Vec2::new(inner.width() * level, inner.height()),
            );
            painter.rect_filled(fill_rect, CornerRadius::same(2), fill_color);
        }
        let hold = self.peak_hold.clamp(0.0, 1.0);
        if hold > 0.01 {
            let hold_x = inner.left() + inner.width() * hold;
            painter.line_segment(
                [
                    Pos2::new(hold_x, inner.top()),
                    Pos2::new(hold_x, inner.bottom()),
                ],
                Stroke::new(2.0, Color32::WHITE),
            );
        }
        let db_text = if self.peak_level <= 1e-4 {
            "-∞ dBFS".to_string()
        } else {
            format!("{:.1} dBFS", self.peak_db())
        };
        response.on_hover_text(format!("Peak level: {db_text}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_timer_formats_minutes_seconds_and_tenths() {
        assert_eq!(format_elapsed(Duration::from_millis(0)), "00:00.0");
        assert_eq!(format_elapsed(Duration::from_millis(1_450)), "00:01.4");
        assert_eq!(format_elapsed(Duration::from_millis(65_900)), "01:05.9");
        assert_eq!(format_elapsed(Duration::from_millis(600_000)), "10:00.0");
    }

    #[test]
    fn clip_filename_sanitization_strips_invalid_chars() {
        assert_eq!(sanitize_clip_filename("My Clip!"), "My Clip!");
        assert_eq!(sanitize_clip_filename("a/b:c*d?e"), "a_b_c_d_e");
        assert_eq!(sanitize_clip_filename("   ...  "), "recording");
    }

    #[test]
    fn recorder_state_transitions_idle_recording_recorded_saved() {
        let mut rec = RecorderPanelState::default();
        assert!(!rec.is_recording());
        assert!(!rec.is_recorded());
        assert_eq!(rec.source, CaptureSource::Microphone);

        rec.source = CaptureSource::Both;
        let t0 = Instant::now();
        let path = PathBuf::from("test_clip.wav");
        rec.begin_recording(t0, path.clone(), false);
        assert!(rec.is_recording());
        assert!(!rec.is_recorded());

        let t1 = t0 + Duration::from_millis(2_500);
        assert_eq!(rec.elapsed_at(t1), Duration::from_millis(2_500));

        let dur = rec.finish_recording(t1, None).expect("finished duration");
        assert_eq!(dur, Duration::from_millis(2_500));
        assert!(!rec.is_recording());
        assert!(rec.is_recorded());

        rec.mark_saved("My Recording");
        assert!(!rec.is_recording());
        assert!(!rec.is_recorded());
        assert_eq!(rec.clip_name, "Recording 2");
        assert!(rec.status_message.contains("My Recording"));
    }

    #[test]
    fn recorder_discard_returns_to_idle() {
        let mut rec = RecorderPanelState::default();
        let t0 = Instant::now();
        rec.begin_recording(t0, PathBuf::from("discard.wav"), true);
        rec.finish_recording(t0 + Duration::from_secs(1), None);
        assert!(rec.is_recorded());

        rec.discard();
        assert_eq!(rec.phase, RecorderPhase::Idle);
        assert_eq!(rec.peak_level, 0.0);
        assert_eq!(rec.peak_hold, 0.0);
    }

    #[test]
    fn meter_smoothing_and_peak_hold_behave_cleanly() {
        let mut rec = RecorderPanelState::default();
        rec.update_meter(0.8);
        assert!(rec.peak_level > 0.3 && rec.peak_level < 0.8);
        assert!((rec.peak_hold - 0.8).abs() < 1e-5);

        // Subsequent silence decays peak_hold gradually rather than dropping instantly.
        rec.update_meter(0.0);
        assert!(rec.peak_hold < 0.8 && rec.peak_hold > 0.7);

        // Non-finite input is treated as silence.
        rec.update_meter(f32::NAN);
        assert!(rec.peak_level.is_finite());
    }

    #[test]
    fn fallback_wav_writes_valid_riff_header() {
        let path = std::env::temp_dir().join(format!(
            "deckpad-rec-test-{}.wav",
            uuid::Uuid::new_v4()
        ));
        write_fallback_wav(&path, Duration::from_millis(250)).expect("write wav");
        let bytes = std::fs::read(&path).expect("read wav");
        assert!(bytes.len() > 44);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let _ = std::fs::remove_file(&path);
    }
}
