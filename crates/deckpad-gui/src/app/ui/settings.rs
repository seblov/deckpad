//! Settings tab: categorized Audio I/O, playback/normalization, hotkeys, integrations.

use super::{field_label, secondary_text};
use crate::app::{
    DeckPadApp, NORMALIZE_MAX_LUFS, NORMALIZE_MIN_LUFS, NORMALIZE_SOUNDPAD_OFFSET, NormalizeUnit,
    UpdateUiState, playback_mode_label, routing_label,
};
use crate::theme::{self, ButtonKind, colors};
use deckpad_core::config::RuntimeMode;
use deckpad_core::ipc::IpcAudioDevice;
use deckpad_core::sound::{PlaybackMode, RoutingTarget};
use deckpad_core::updater::{CURRENT_VERSION, RELEASES_PAGE_URL, format_bytes};
use eframe::egui::{self, Margin, RichText, ScrollArea, Vec2};

fn device_option_label(device: &IpcAudioDevice) -> String {
    if device.is_default {
        format!("{} (default)", device.name)
    } else {
        device.name.clone()
    }
}

fn device_matches_selection(device: &IpcAudioDevice, selected: &str) -> bool {
    device.name == selected || device.id == selected
}

fn device_dropdown(
    ui: &mut egui::Ui,
    id_salt: &str,
    devices: &[IpcAudioDevice],
    selected: &mut Option<String>,
) {
    device_dropdown_with_none_label(ui, id_salt, "System default", devices, selected);
}

fn device_dropdown_with_none_label(
    ui: &mut egui::Ui,
    id_salt: &str,
    none_label: &str,
    devices: &[IpcAudioDevice],
    selected: &mut Option<String>,
) {
    let selected_label = match selected {
        None => none_label.to_string(),
        Some(selected) => devices
            .iter()
            .find(|device| device_matches_selection(device, selected))
            .map(device_option_label)
            .unwrap_or_else(|| format!("Unavailable device ({selected})")),
    };
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(selected_label)
        .width(340.0)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(selected.is_none(), none_label)
                .clicked()
            {
                *selected = None;
            }
            for device in devices {
                let is_selected = selected
                    .as_deref()
                    .is_some_and(|value| device_matches_selection(device, value));
                if ui
                    .selectable_label(is_selected, device_option_label(device))
                    .clicked()
                {
                    // Config stores the CPAL device name so the daemon can open the stream.
                    *selected = Some(device.name.clone());
                }
            }
        });
}

impl DeckPadApp {
    pub(super) fn ui_settings(&mut self, ui: &mut egui::Ui) {
        if !self.audio_devices_loaded {
            self.refresh_audio_devices();
        }
        if self.ipc.is_connected() && !self.settings_loaded {
            self.load_config_from_daemon();
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(24, 16)),
            )
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("settings_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(820.0);

                        theme::settings_card(ui, "Run Mode", |ui| {
                            self.ui_runtime_mode_settings(ui);
                        });
                        ui.add_space(16.0);

                        theme::settings_card(ui, "Audio Input & Output", |ui| {
                            self.ui_audio_settings(ui);
                        });
                        ui.add_space(16.0);

                        theme::settings_card(ui, "Playback & Normalization", |ui| {
                            self.ui_playback_settings(ui);
                        });
                        ui.add_space(16.0);

                        theme::settings_card(ui, "Hotkeys & Push-to-Talk", |ui| {
                            self.ui_hotkey_settings(ui);
                        });
                        ui.add_space(16.0);

                        theme::settings_card(ui, "Integrations", |ui| {
                            self.ui_integration_settings(ui);
                        });
                        ui.add_space(16.0);

                        theme::settings_card(ui, "Updates", |ui| {
                            self.ui_update_settings(ui);
                        });
                        ui.add_space(20.0);

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(12.0, 8.0);
                            if theme::button(ui, "Save Settings", ButtonKind::Primary, true)
                                .clicked()
                            {
                                self.save_settings();
                            }
                            if !self.settings_status.is_empty() {
                                let is_error = self.settings_status.starts_with("Could not")
                                    || self.settings_status.starts_with("No config");
                                let color = if is_error {
                                    colors::ERROR
                                } else {
                                    colors::TEXT_SECONDARY
                                };
                                ui.label(
                                    RichText::new(&self.settings_status)
                                        .small()
                                        .color(color),
                                );
                            }
                        });
                    });
            });
    }

    fn ui_audio_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(12.0, 8.0);
            secondary_text(ui, self.audio_devices_summary());
            if theme::button(ui, "Refresh Devices", ButtonKind::Secondary, true).clicked() {
                self.refresh_audio_devices();
            }
            if theme::button(ui, "Apply Devices", ButtonKind::Secondary, true).clicked() {
                self.apply_audio_devices();
            }
        });
        if let Some(error) = &self.audio_devices_error {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Audio device error: {error}"))
                    .small()
                    .color(colors::ERROR),
            );
        }
        ui.add_space(8.0);

        let inputs: Vec<IpcAudioDevice> = self
            .audio_devices
            .iter()
            .filter(|device| device.is_input)
            .cloned()
            .collect();
        let outputs: Vec<IpcAudioDevice> = self
            .audio_devices
            .iter()
            .filter(|device| device.is_output)
            .cloned()
            .collect();
        egui::Grid::new("audio_device_grid")
            .num_columns(2)
            .spacing([16.0, 12.0])
            .show(ui, |ui| {
                field_label(ui, "Microphone input");
                device_dropdown(
                    ui,
                    "input_device",
                    &inputs,
                    &mut self.config.audio.input_device,
                );
                ui.end_row();

                field_label(ui, "Speaker output");
                device_dropdown(
                    ui,
                    "output_device",
                    &outputs,
                    &mut self.config.audio.output_device,
                );
                ui.end_row();

                field_label(ui, "Mic / Virtual output");
                device_dropdown_with_none_label(
                    ui,
                    "mic_output_device",
                    "None (use APO / disabled)",
                    &outputs,
                    &mut self.config.audio.mic_output_device,
                );
                ui.end_row();
            });
        ui.add_space(4.0);
        secondary_text(
            ui,
            "Tip: Select an Elgato Wave Link channel or VB-Cable Input as Mic / Virtual output to send soundboard audio to Discord in parallel with your headphones (no APO or admin required).",
        );

        if self.audio_devices_loaded && self.audio_devices.is_empty() && self.audio_devices_error.is_none() {
            ui.add_space(6.0);
            secondary_text(ui, "No audio devices were reported.");
        }
        if !self.ipc.is_connected() {
            ui.add_space(6.0);
            secondary_text(
                ui,
                "Showing local audio devices. Start the DeckPad engine above to apply live audio routing.",
            );
        }

        #[cfg(windows)]
        {
            ui.add_space(12.0);
            let apo_installed = self.is_windows_apo_installed();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);
                let (status_text, status_color) = if apo_installed {
                    ("Windows Mic Injection (APO): Installed", colors::CONNECTED)
                } else {
                    (
                        "Windows Mic Injection (APO): Not installed — Discord/apps won't hear sounds until installed",
                        colors::WARNING,
                    )
                };
                ui.label(RichText::new(status_text).small().color(status_color));
                let install_label = if apo_installed {
                    "Reinstall Mic Injection (Admin)"
                } else {
                    "Install Mic Injection (Admin)"
                };
                let install_kind = if apo_installed {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Primary
                };
                if theme::button(ui, install_label, install_kind, true).clicked() {
                    self.install_windows_apo();
                }
                if apo_installed
                    && theme::button(ui, "Uninstall Mic Injection", ButtonKind::Destructive, true)
                        .clicked()
                {
                    self.uninstall_windows_apo();
                }
            });
            ui.add_space(4.0);
            secondary_text(
                ui,
                "Attaches DeckPad's audio driver (APO) to your selected microphone (or all active microphones when System default is selected) and restarts Windows Audio.",
            );
            if !self.settings_status.is_empty()
                && self.settings_status.contains("Mic Injection")
            {
                ui.add_space(4.0);
                let is_err = self.settings_status.starts_with("Could not");
                ui.label(
                    RichText::new(&self.settings_status)
                        .small()
                        .color(if is_err { colors::ERROR } else { colors::CONNECTED }),
                );
            }
        }
    }

    fn ui_runtime_mode_settings(&mut self, ui: &mut egui::Ui) {
        let mode = self.config.runtime.mode;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
            if theme::choice_button(
                ui,
                "With DeckPad App (GUI)",
                mode == RuntimeMode::AppManaged,
            )
            .clicked()
            {
                self.set_runtime_mode(RuntimeMode::AppManaged);
            }
            if theme::choice_button(
                ui,
                "Headless Background Service",
                mode == RuntimeMode::HeadlessService,
            )
            .clicked()
            {
                self.set_runtime_mode(RuntimeMode::HeadlessService);
            }
        });
        ui.add_space(6.0);
        match self.config.runtime.mode {
            RuntimeMode::AppManaged => {
                secondary_text(
                    ui,
                    "DeckPad starts its audio & Stream Deck engine automatically when you open the app and stops it when you close the window.",
                );
            }
            RuntimeMode::HeadlessService => {
                secondary_text(
                    ui,
                    "Runs the audio & Stream Deck engine as an independent background service (deckpad-daemon) so hotkeys, audio, and physical Stream Decks keep working even when this window is closed.",
                );
            }
        }
        ui.add_space(8.0);
        let mut minimize_to_tray = self.config.runtime.minimize_to_tray;
        if theme::checkbox(
            ui,
            &mut minimize_to_tray,
            "Minimize / close window to system tray",
        )
        .changed()
        {
            self.config.runtime.minimize_to_tray = minimize_to_tray;
        }
        ui.add_space(4.0);
        secondary_text(
            ui,
            "When enabled, closing the window hides DeckPad to the system tray (use Quit in the tray menu to exit).",
        );
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);
            if self.ipc.is_connected() {
                ui.label(
                    RichText::new(format!(
                        "Engine running ({})",
                        if self.backend_name.is_empty() {
                            "connected"
                        } else {
                            &self.backend_name
                        }
                    ))
                    .small()
                    .color(colors::CONNECTED),
                );
            } else {
                let start_label = if self.config.runtime.mode == RuntimeMode::HeadlessService {
                    "Start Headless Service"
                } else {
                    "Start Engine"
                };
                if theme::button(ui, start_label, ButtonKind::Primary, true).clicked() {
                    self.start_engine();
                }
                if theme::button(ui, "Connect to Running Service", ButtonKind::Secondary, true)
                    .clicked()
                {
                    self.reconnect_daemon();
                }
            }
        });
    }

    fn ui_playback_settings(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("playback_settings_grid")
            .num_columns(2)
            .spacing([16.0, 12.0])
            .show(ui, |ui| {
                field_label(ui, "Default routing");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for target in [
                        RoutingTarget::MicAndSpeakers,
                        RoutingTarget::MicOnly,
                        RoutingTarget::SpeakersOnly,
                    ] {
                        if theme::choice_button(
                            ui,
                            routing_label(target),
                            self.config.audio.default_routing == target,
                        )
                        .clicked()
                        {
                            self.config.audio.default_routing = target;
                        }
                    }
                });
                ui.end_row();

                field_label(ui, "Playback mode");
                egui::ComboBox::from_id_salt("settings_playback_mode")
                    .selected_text(playback_mode_label(self.config.audio.playback_mode))
                    .width(180.0)
                    .show_ui(ui, |ui| {
                        for mode in [
                            PlaybackMode::StopPrevious,
                            PlaybackMode::Overlap,
                            PlaybackMode::Loop,
                            PlaybackMode::Queue,
                        ] {
                            if ui
                                .selectable_label(
                                    self.config.audio.playback_mode == mode,
                                    playback_mode_label(mode),
                                )
                                .clicked()
                            {
                                self.config.audio.playback_mode = mode;
                            }
                        }
                    });
                ui.end_row();

                field_label(ui, "Normalization target");
                ui.vertical(|ui| {
                    let mut normalize_enabled = self.config.audio.auto_normalize_db.is_some();
                    if theme::checkbox(ui, &mut normalize_enabled, "Auto-normalize playback")
                        .changed()
                    {
                        self.set_normalize_enabled(normalize_enabled);
                    }
                    if normalize_enabled {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                            for unit in NormalizeUnit::ALL {
                                if theme::choice_button(
                                    ui,
                                    unit.label(),
                                    self.normalize_unit == unit,
                                )
                                .clicked()
                                {
                                    self.normalize_unit = unit;
                                }
                            }
                            match self.normalize_unit {
                                NormalizeUnit::SoundpadDb => {
                                    let mut value = self.normalize_soundpad_db_value();
                                    let range = (NORMALIZE_MIN_LUFS + NORMALIZE_SOUNDPAD_OFFSET)
                                        ..=(NORMALIZE_MAX_LUFS + NORMALIZE_SOUNDPAD_OFFSET);
                                    if theme::slider(ui, &mut value, range, 150.0).changed() {
                                        self.set_normalize_soundpad_db(value);
                                    }
                                }
                                NormalizeUnit::Lufs => {
                                    let mut value = self.normalize_lufs_value();
                                    if theme::slider(
                                        ui,
                                        &mut value,
                                        NORMALIZE_MIN_LUFS..=NORMALIZE_MAX_LUFS,
                                        150.0,
                                    )
                                    .changed()
                                    {
                                        self.set_normalize_lufs(value);
                                    }
                                }
                            }
                            if let Some(readout) = self.normalization_readout() {
                                ui.label(
                                    RichText::new(readout)
                                        .monospace()
                                        .small()
                                        .color(colors::TEXT_SECONDARY),
                                );
                            }
                        });
                    } else {
                        secondary_text(ui, "Normalization is off.");
                    }
                });
                ui.end_row();

                field_label(ui, "Mic during playback");
                let mut mute_during_playback = self.config.audio.mute_mic_during_playback;
                if theme::checkbox(
                    ui,
                    &mut mute_during_playback,
                    "Mute microphone while sounds play",
                )
                .changed()
                {
                    self.config.audio.mute_mic_during_playback = mute_during_playback;
                }
                ui.end_row();
            });
    }

    fn ui_hotkey_settings(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("hotkeys_settings_grid")
            .num_columns(2)
            .spacing([16.0, 12.0])
            .show(ui, |ui| {
                field_label(ui, "Global hotkeys");
                let mut enabled = self.config.hotkeys.global_hotkeys_enabled;
                if theme::checkbox(ui, &mut enabled, "Enable global hotkeys").changed() {
                    self.config.hotkeys.global_hotkeys_enabled = enabled;
                }
                ui.end_row();

                field_label(ui, "Push-to-talk key");
                ui.vertical(|ui| {
                    theme::text_input(ui, &mut self.ptt_key_input, "e.g. F13", 180.0);
                    ui.add_space(4.0);
                    secondary_text(
                        ui,
                        "Optional key held while sounds route to the microphone. Leave blank to disable.",
                    );
                });
                ui.end_row();
            });
    }

    fn ui_integration_settings(&mut self, ui: &mut egui::Ui) {
        let mut remote_control = self.config.compatibility.soundpad_remote_control_enabled;
        if theme::checkbox(
            ui,
            &mut remote_control,
            "Enable Soundpad Remote Control pipe",
        )
        .changed()
        {
            self.config.compatibility.soundpad_remote_control_enabled = remote_control;
        }
        ui.add_space(4.0);
        secondary_text(
            ui,
            "Compatibility endpoint: \\\\.\\pipe\\sp_remote_control on Windows.",
        );
        ui.add_space(12.0);

        let mut allow_fallback = self.config.audio.windows_allow_virtual_fallback;
        if theme::checkbox(
            ui,
            &mut allow_fallback,
            "Allow Windows virtual-device fallback",
        )
        .changed()
        {
            self.config.audio.windows_allow_virtual_fallback = allow_fallback;
        }
        ui.add_space(4.0);
        let apo_status = if !cfg!(windows) {
            "Windows APO: available on Windows only."
        } else if self.config.audio.windows_allow_virtual_fallback {
            "Windows APO preferred; WASAPI / virtual-device fallback allowed."
        } else {
            "Windows APO required; virtual-device fallback disabled."
        };
        secondary_text(ui, apo_status);
    }

    fn ui_update_settings(&mut self, ui: &mut egui::Ui) {
        let busy = matches!(
            self.update_state,
            UpdateUiState::Checking | UpdateUiState::Downloading { .. }
        );
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(12.0, 8.0);
            secondary_text(
                ui,
                format!(
                    "Installed: v{CURRENT_VERSION} · Package: {}",
                    self.install_kind.label()
                ),
            );
            if theme::button(ui, "Check for Updates", ButtonKind::Secondary, !busy).clicked() {
                self.check_for_updates_async();
            }
            if theme::button(ui, "Releases Page", ButtonKind::Secondary, true).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(RELEASES_PAGE_URL));
            }
        });

        ui.add_space(8.0);
        match self.update_state.clone() {
            UpdateUiState::Idle => {
                secondary_text(
                    ui,
                    "Checks GitHub Releases (seblov/deckpad) for newer installers. Installing an update closes DeckPad, updates silently in the background, and relaunches automatically.",
                );
            }
            UpdateUiState::Checking => {
                secondary_text(ui, "Checking GitHub Releases...");
            }
            UpdateUiState::UpToDate {
                latest,
                release_url,
            } => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("DeckPad is up to date (v{latest})."))
                            .small()
                            .color(colors::CONNECTED),
                    );
                    if ui.small_button("View release").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(release_url));
                    }
                });
            }
            UpdateUiState::Available(release) => {
                ui.label(
                    RichText::new(format!(
                        "New version available: {} ({})",
                        release.tag_name, release.name
                    ))
                    .small()
                    .color(colors::ACCENT),
                );
                if let Some(asset) = &release.matched_asset {
                    ui.add_space(4.0);
                    secondary_text(
                        ui,
                        format!(
                            "Matched installer: {} ({})",
                            asset.name,
                            format_bytes(asset.size)
                        ),
                    );
                } else {
                    ui.add_space(4.0);
                    secondary_text(
                        ui,
                        "No automatic installer asset matched this platform; open the release page to download manually.",
                    );
                }
                if !release.body.trim().is_empty() {
                    ui.add_space(4.0);
                    let preview: String = release
                        .body
                        .lines()
                        .take(6)
                        .collect::<Vec<_>>()
                        .join("\n");
                    secondary_text(ui, preview);
                }
                ui.add_space(8.0);
                secondary_text(
                    ui,
                    "DeckPad will close, install the update silently in the background, and relaunch automatically.",
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);
                    if release.matched_asset.is_some()
                        && theme::button(ui, "Install Update & Relaunch", ButtonKind::Primary, true)
                            .clicked()
                    {
                        self.download_and_install_update_async(release.clone());
                    }
                    if theme::button(ui, "Open Release Notes", ButtonKind::Secondary, true)
                        .clicked()
                    {
                        ui.ctx()
                            .open_url(egui::OpenUrl::new_tab(release.html_url.clone()));
                    }
                });
            }
            UpdateUiState::Downloading { release } => {
                let asset_name = release
                    .matched_asset
                    .as_ref()
                    .map(|a| a.name.as_str())
                    .unwrap_or(&release.tag_name);
                secondary_text(
                    ui,
                    format!(
                        "Downloading {asset_name}... DeckPad will then close, install silently, and relaunch automatically."
                    ),
                );
            }
            UpdateUiState::Applied(outcome) => {
                let verified = if outcome.checksum_verified {
                    " (SHA-256 verified)"
                } else {
                    ""
                };
                ui.label(
                    RichText::new(format!("{}{verified}", outcome.message))
                        .small()
                        .color(colors::CONNECTED),
                );
            }
            UpdateUiState::Error(err) => {
                ui.label(
                    RichText::new(format!("Update check failed: {err}"))
                        .small()
                        .color(colors::ERROR),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_selection_matches_names_and_ids() {
        let device = IpcAudioDevice {
            id: "cpal-id:output".into(),
            name: "Speakers (USB Audio)".into(),
            is_input: false,
            is_output: true,
            is_default: true,
        };
        assert!(device_matches_selection(&device, "Speakers (USB Audio)"));
        assert!(device_matches_selection(&device, "cpal-id:output"));
        assert!(!device_matches_selection(&device, "Speakers (Other)"));
        assert_eq!(device_option_label(&device), "Speakers (USB Audio) (default)");
    }
}
