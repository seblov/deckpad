mod apo;

use std::io::{Read, Write};

use anyhow::{Context, Result};
use clap::{ArgAction, Parser, Subcommand};
use deckpad_core::ipc::{
    default_ipc_endpoint, read_frame, write_frame, DaemonCommand, DaemonResponse, IpcAudioDevice,
    PhysicalDeckInfo,
};
use deckpad_core::sound::{RoutingTarget, SoundId};
use deckpad_core::updater::{
    CURRENT_VERSION, InstallKind, UpdateCheckResult, check_for_updates, download_and_apply_update,
    format_bytes,
};

#[derive(Debug, Parser)]
#[command(name = "deckpad", about = "CLI client for deckpad-daemon")]
struct Cli {
    /// Path to the daemon IPC endpoint (Windows Named Pipe or Unix socket).
    #[arg(long, global = true, default_value_t = default_ipc_endpoint())]
    endpoint: String,
    /// Emit compact single-line JSON instead of formatted output.
    #[arg(long, global = true)]
    json: bool,
    /// Print the serialized DaemonCommand without connecting to the daemon.
    #[arg(long, global = true)]
    dry_run: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Ping the daemon.
    Ping,
    /// Query daemon status.
    Status,
    /// Play a sound by 1-based Soundpad-compatible index.
    Play {
        index: u32,
        /// Optional playback routing target.
        #[arg(long, value_parser = parse_routing)]
        routing: Option<RoutingTarget>,
    },
    /// Play a sound by its UUID.
    PlaySound {
        #[arg(value_parser = parse_sound_id)]
        sound_id: SoundId,
        /// Optional playback routing target.
        #[arg(long, value_parser = parse_routing)]
        routing: Option<RoutingTarget>,
    },
    /// Stop all playing sounds.
    Stop,
    /// Toggle pause on active playback.
    Pause,
    /// Set master volume in decibels.
    SetVolume {
        #[arg(allow_negative_numbers = true)]
        db: f32,
    },
    /// Mute or unmute the microphone (`true` mutes, `false` unmutes).
    SetMicMute {
        #[arg(action = ArgAction::Set, value_parser = clap::value_parser!(bool))]
        muted: bool,
    },
    /// Trigger a key on a connected deck.
    TriggerKey { deck_id: String, key_index: usize },
    /// List available audio input and output devices.
    Devices,
    /// List physical Stream Decks known to the daemon.
    Decks,
    /// Refresh physical Stream Deck discovery.
    RefreshDecks,
    /// Set a physical deck's brightness percentage.
    DeckBrightness { deck_id: String, percent: u8 },
    /// Push the current layout to a physical deck's hardware.
    PushDeck { deck_id: String },
    /// Reset a physical deck to its default state.
    ResetDeck { deck_id: String },
    /// Fetch the daemon's current configuration.
    Config,
    /// Check GitHub Releases for a newer DeckPad version (and optionally download/install it).
    Update {
        /// Download and launch/apply the matching installer if a newer release is available.
        #[arg(long)]
        install: bool,
    },
    /// Manage Windows APO microphone injection (install, uninstall, status).
    Apo {
        #[command(subcommand)]
        action: apo::ApoCommand,
    },
}

impl Command {
    fn into_daemon_command(self) -> Option<DaemonCommand> {
        Some(match self {
            Command::Ping => DaemonCommand::Ping,
            Command::Status => DaemonCommand::GetStatus,
            Command::Play { index, routing } => DaemonCommand::PlayIndex { index, routing },
            Command::PlaySound { sound_id, routing } => {
                DaemonCommand::PlaySound { sound_id, routing }
            }
            Command::Stop => DaemonCommand::StopAll,
            Command::Pause => DaemonCommand::TogglePause,
            Command::SetVolume { db } => DaemonCommand::SetMasterVolumeDb(db),
            Command::SetMicMute { muted } => DaemonCommand::SetMicMuted(muted),
            Command::TriggerKey {
                deck_id,
                key_index,
            } => DaemonCommand::TriggerDeckKey {
                deck_id,
                key_index,
            },
            Command::Devices => DaemonCommand::ListAudioDevices,
            Command::Decks => DaemonCommand::ListPhysicalDecks,
            Command::RefreshDecks => DaemonCommand::RefreshPhysicalDecks,
            Command::DeckBrightness { deck_id, percent } => {
                DaemonCommand::SetDeckBrightness { deck_id, percent }
            }
            Command::PushDeck { deck_id } => DaemonCommand::PushDeckToHardware { deck_id },
            Command::ResetDeck { deck_id } => DaemonCommand::ResetPhysicalDeck { deck_id },
            Command::Config => DaemonCommand::GetConfig,
            Command::Update { .. } | Command::Apo { .. } => return None,
        })
    }
}

fn parse_routing(raw: &str) -> Result<RoutingTarget, String> {
    match raw {
        "mic-and-speakers" => Ok(RoutingTarget::MicAndSpeakers),
        "mic-only" => Ok(RoutingTarget::MicOnly),
        "speakers-only" => Ok(RoutingTarget::SpeakersOnly),
        other => Err(format!(
            "invalid routing '{other}'; expected mic-and-speakers, mic-only, or speakers-only"
        )),
    }
}

fn parse_sound_id(raw: &str) -> Result<SoundId, String> {
    raw.parse::<uuid::Uuid>()
        .map(SoundId)
        .map_err(|err| format!("invalid sound UUID '{raw}': {err}"))
}

#[cfg(windows)]
type IpcStream = std::fs::File;
#[cfg(unix)]
type IpcStream = std::os::unix::net::UnixStream;

#[cfg(windows)]
fn connect_stream(endpoint: &str) -> std::io::Result<IpcStream> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(endpoint)
}

#[cfg(unix)]
fn connect_stream(endpoint: &str) -> std::io::Result<IpcStream> {
    std::os::unix::net::UnixStream::connect(endpoint)
}

struct IpcClient<S> {
    stream: S,
}

impl<S: Read + Write> IpcClient<S> {
    fn new(stream: S) -> Self {
        Self { stream }
    }

    fn request(&mut self, command: &DaemonCommand) -> Result<DaemonResponse> {
        write_frame(&mut self.stream, command)?;
        Ok(read_frame(&mut self.stream)?)
    }
}

impl IpcClient<IpcStream> {
    fn connect(endpoint: &str) -> Result<Self> {
        let stream = connect_stream(endpoint)
            .with_context(|| format!("failed to connect to deckpad-daemon at {endpoint}"))?;
        Ok(Self::new(stream))
    }
}

fn format_response(response: &DaemonResponse, json: bool) -> Result<String> {
    if json {
        return Ok(serde_json::to_string(response)?);
    }
    match response {
        DaemonResponse::AudioDevices(devices) => Ok(format_audio_devices(devices)),
        DaemonResponse::PhysicalDecks {
            decks,
            elgato_software_running,
        } => Ok(format_physical_decks(decks, *elgato_software_running)),
        DaemonResponse::Config(config) => Ok(config.to_toml()?.trim_end().to_string()),
        _ => Ok(serde_json::to_string_pretty(response)?),
    }
}

fn format_audio_devices(devices: &[IpcAudioDevice]) -> String {
    if devices.is_empty() {
        return "no audio devices found".to_string();
    }
    devices
        .iter()
        .map(|device| {
            let mut tags = Vec::new();
            if device.is_input {
                tags.push("input");
            }
            if device.is_output {
                tags.push("output");
            }
            if device.is_default {
                tags.push("default");
            }
            let tags = if tags.is_empty() {
                "none".to_string()
            } else {
                tags.join(", ")
            };
            format!("{} [{}] ({tags})", device.name, device.id)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_physical_decks(decks: &[PhysicalDeckInfo], elgato_software_running: bool) -> String {
    let mut lines: Vec<String> = if decks.is_empty() {
        vec!["no physical decks found".to_string()]
    } else {
        decks
            .iter()
            .map(|deck| {
                let serial = deck.serial.as_deref().unwrap_or("none");
                format!(
                    "{} [{}] {:?} {}x{} brightness={}% serial={}",
                    deck.name, deck.id, deck.kind, deck.rows, deck.cols, deck.brightness, serial
                )
            })
            .collect()
    };
    if elgato_software_running {
        lines.push("warning: Elgato Stream Deck software is running".to_string());
    }
    lines.join("\n")
}

fn run_update(install: bool, json: bool) -> Result<()> {
    let kind = InstallKind::detect();
    let check = check_for_updates()?;
    if json && !install {
        println!("{}", serde_json::to_string(&check)?);
        return Ok(());
    }
    match check {
        UpdateCheckResult::UpToDate {
            current,
            latest,
            release_url,
        } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({
                        "status": "up_to_date",
                        "current": current.to_string(),
                        "latest": latest.to_string(),
                        "release_url": release_url,
                    }))?
                );
            } else {
                println!("DeckPad v{current} is up to date (latest: v{latest}).");
            }
        }
        UpdateCheckResult::UpdateAvailable { current, release } => {
            if !install {
                println!(
                    "Update available: v{current} -> {} ({})",
                    release.tag_name, release.html_url
                );
                if let Some(asset) = &release.matched_asset {
                    println!(
                        "Matched asset for {}: {} ({})",
                        kind.label(),
                        asset.name,
                        format_bytes(asset.size)
                    );
                    println!("Run `deckpad-cli update --install` to download and apply it.");
                } else {
                    println!(
                        "No matching asset for {} (current version: v{CURRENT_VERSION}). Download from: {}",
                        kind.label(),
                        release.html_url
                    );
                }
                return Ok(());
            }
            let outcome = download_and_apply_update(&release, kind)?;
            if json {
                println!("{}", serde_json::to_string(&outcome)?);
            } else {
                println!("{}", outcome.message);
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let Cli {
        endpoint,
        json,
        dry_run,
        command,
    } = Cli::parse();

    if let Command::Update { install } = command {
        return run_update(install, json);
    }
    if let Command::Apo { action } = command {
        return apo::run_apo_command(action);
    }

    let command = command
        .into_daemon_command()
        .expect("non-update commands map to DaemonCommand");

    if dry_run {
        let output = if json {
            serde_json::to_string(&command)?
        } else {
            serde_json::to_string_pretty(&command)?
        };
        println!("{output}");
        return Ok(());
    }

    let mut client = IpcClient::connect(&endpoint)?;
    let response = client.request(&command)?;
    println!("{}", format_response(&response, json)?);

    if let DaemonResponse::Error(message) = response {
        anyhow::bail!("{message}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use deckpad_core::ipc::{decode_frame, encode_frame, DaemonStatus};
    use std::io::Cursor;

    fn mapped(args: &[&str]) -> DaemonCommand {
        Cli::try_parse_from(args)
            .expect("parse cli args")
            .command
            .into_daemon_command()
            .expect("expected daemon command")
    }

    #[test]
    fn parses_global_flags_and_default_endpoint() {
        let cli = Cli::try_parse_from(["deckpad", "--json", "--dry-run", "status"]).unwrap();
        assert_eq!(cli.endpoint, default_ipc_endpoint());
        assert!(cli.json);
        assert!(cli.dry_run);
        assert_eq!(
            cli.command.into_daemon_command(),
            Some(DaemonCommand::GetStatus)
        );
    }

    #[test]
    fn parses_endpoint_flag_before_or_after_subcommand() {
        let before = Cli::try_parse_from([
            "deckpad",
            "--endpoint",
            r"\\.\pipe\custom",
            "ping",
        ])
        .unwrap();
        assert_eq!(before.endpoint, r"\\.\pipe\custom");
        assert_eq!(before.command.into_daemon_command(), Some(DaemonCommand::Ping));

        let after = Cli::try_parse_from([
            "deckpad",
            "ping",
            "--endpoint",
            r"\\.\pipe\custom",
        ])
        .unwrap();
        assert_eq!(after.endpoint, r"\\.\pipe\custom");
        assert_eq!(after.command.into_daemon_command(), Some(DaemonCommand::Ping));
    }

    #[test]
    fn maps_all_daemon_commands() {
        assert_eq!(mapped(&["deckpad", "ping"]), DaemonCommand::Ping);
        assert_eq!(mapped(&["deckpad", "status"]), DaemonCommand::GetStatus);
        assert_eq!(
            mapped(&["deckpad", "play", "3"]),
            DaemonCommand::PlayIndex {
                index: 3,
                routing: None,
            }
        );
        assert_eq!(
            mapped(&["deckpad", "play", "3", "--routing", "mic-only"]),
            DaemonCommand::PlayIndex {
                index: 3,
                routing: Some(RoutingTarget::MicOnly),
            }
        );

        let uuid = "6f1c1c7e-2b0a-4a3e-9d1f-9d2f1c8a4b5c";
        let sound_id = SoundId(uuid.parse().unwrap());
        assert_eq!(
            mapped(&["deckpad", "play-sound", uuid]),
            DaemonCommand::PlaySound {
                sound_id,
                routing: None,
            }
        );
        assert_eq!(
            mapped(&[
                "deckpad",
                "play-sound",
                uuid,
                "--routing",
                "speakers-only"
            ]),
            DaemonCommand::PlaySound {
                sound_id,
                routing: Some(RoutingTarget::SpeakersOnly),
            }
        );

        assert_eq!(mapped(&["deckpad", "stop"]), DaemonCommand::StopAll);
        assert_eq!(mapped(&["deckpad", "pause"]), DaemonCommand::TogglePause);
        assert_eq!(
            mapped(&["deckpad", "set-volume", "-6.5"]),
            DaemonCommand::SetMasterVolumeDb(-6.5)
        );
        assert_eq!(
            mapped(&["deckpad", "set-mic-mute", "true"]),
            DaemonCommand::SetMicMuted(true)
        );
        assert_eq!(
            mapped(&["deckpad", "set-mic-mute", "false"]),
            DaemonCommand::SetMicMuted(false)
        );
        assert_eq!(
            mapped(&["deckpad", "trigger-key", "deck-1", "4"]),
            DaemonCommand::TriggerDeckKey {
                deck_id: "deck-1".to_string(),
                key_index: 4,
            }
        );
        assert_eq!(
            mapped(&["deckpad", "devices"]),
            DaemonCommand::ListAudioDevices
        );
        assert_eq!(
            mapped(&["deckpad", "decks"]),
            DaemonCommand::ListPhysicalDecks
        );
        assert_eq!(
            mapped(&["deckpad", "refresh-decks"]),
            DaemonCommand::RefreshPhysicalDecks
        );
        assert_eq!(
            mapped(&["deckpad", "deck-brightness", "deck-1", "60"]),
            DaemonCommand::SetDeckBrightness {
                deck_id: "deck-1".to_string(),
                percent: 60,
            }
        );
        assert_eq!(
            mapped(&["deckpad", "push-deck", "deck-1"]),
            DaemonCommand::PushDeckToHardware {
                deck_id: "deck-1".to_string(),
            }
        );
        assert_eq!(
            mapped(&["deckpad", "reset-deck", "deck-1"]),
            DaemonCommand::ResetPhysicalDeck {
                deck_id: "deck-1".to_string(),
            }
        );
        assert_eq!(mapped(&["deckpad", "config"]), DaemonCommand::GetConfig);
    }

    #[test]
    fn rejects_invalid_arguments() {
        assert!(Cli::try_parse_from(["deckpad", "play", "abc"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "play", "1", "--routing", "bogus"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "play-sound", "not-a-uuid"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "set-mic-mute", "maybe"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "trigger-key", "deck-1", "-1"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "deck-brightness", "deck-1"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "deck-brightness", "deck-1", "300"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "push-deck"]).is_err());
        assert!(Cli::try_parse_from(["deckpad", "reset-deck"]).is_err());
    }

    #[test]
    fn formats_new_responses_for_humans_and_json() {
        let devices = vec![
            IpcAudioDevice {
                id: "device-1".to_string(),
                name: "Speakers".to_string(),
                is_input: false,
                is_output: true,
                is_default: true,
            },
            IpcAudioDevice {
                id: "device-2".to_string(),
                name: "Microphone".to_string(),
                is_input: true,
                is_output: false,
                is_default: false,
            },
        ];
        let audio = DaemonResponse::AudioDevices(devices);
        assert_eq!(
            format_response(&audio, false).unwrap(),
            "Speakers [device-1] (output, default)\nMicrophone [device-2] (input)"
        );
        assert_eq!(
            format_response(&audio, true).unwrap(),
            serde_json::to_string(&audio).unwrap()
        );

        let deck = PhysicalDeckInfo {
            id: "deck-1".to_string(),
            name: "Stream Deck MK.2".to_string(),
            kind: deckpad_core::deck::DeckDeviceKind::ElgatoMk2,
            serial: Some("ABC123".to_string()),
            rows: 3,
            cols: 5,
            brightness: 80,
            active_page: 0,
        };
        let decks = DaemonResponse::PhysicalDecks {
            decks: vec![deck],
            elgato_software_running: true,
        };
        assert_eq!(
            format_response(&decks, false).unwrap(),
            "Stream Deck MK.2 [deck-1] ElgatoMk2 3x5 brightness=80% serial=ABC123\nwarning: Elgato Stream Deck software is running"
        );
        let empty_decks = DaemonResponse::PhysicalDecks {
            decks: Vec::new(),
            elgato_software_running: false,
        };
        assert_eq!(
            format_response(&empty_decks, false).unwrap(),
            "no physical decks found"
        );

        let config = DaemonResponse::Config(deckpad_core::config::AppConfig::default());
        assert_eq!(
            format_response(&config, false).unwrap(),
            deckpad_core::config::AppConfig::default()
                .to_toml()
                .unwrap()
                .trim_end()
        );
        assert_eq!(
            format_response(&config, true).unwrap(),
            serde_json::to_string(&config).unwrap()
        );
    }

    struct DuplexPipe {
        written: Vec<u8>,
        incoming: Cursor<Vec<u8>>,
    }

    impl DuplexPipe {
        fn new(incoming: Vec<u8>) -> Self {
            Self {
                written: Vec::new(),
                incoming: Cursor::new(incoming),
            }
        }
    }

    impl Read for DuplexPipe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.incoming.read(buf)
        }
    }

    impl Write for DuplexPipe {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn client_sends_framed_command_and_reads_status_response() {
        let status = DaemonStatus {
            backend_name: "test-backend".to_string(),
            active_sounds: 2,
            is_paused: false,
            mic_muted: true,
            master_volume_db: -6.0,
            connected_decks: vec!["deck-1".to_string()],
            audio_stream_active: false,
            audio_error: None,
        };
        let incoming = encode_frame(&DaemonResponse::Status(status.clone())).unwrap();
        let mut client = IpcClient::new(DuplexPipe::new(incoming));
        let command = DaemonCommand::PlayIndex {
            index: 4,
            routing: Some(RoutingTarget::SpeakersOnly),
        };

        let response = client.request(&command).expect("request succeeds");

        assert_eq!(response, DaemonResponse::Status(status));
        let sent: DaemonCommand =
            decode_frame(&client.stream.written).expect("decode written frame");
        assert_eq!(sent, command);
    }

    #[test]
    fn client_surfaces_daemon_error_response() {
        let incoming = encode_frame(&DaemonResponse::Error("sound not found".to_string())).unwrap();
        let mut client = IpcClient::new(DuplexPipe::new(incoming));

        let response = client
            .request(&DaemonCommand::PlayIndex {
                index: 99,
                routing: None,
            })
            .expect("request succeeds");

        assert_eq!(
            response,
            DaemonResponse::Error("sound not found".to_string())
        );
        let sent: DaemonCommand =
            decode_frame(&client.stream.written).expect("decode written frame");
        assert_eq!(
            sent,
            DaemonCommand::PlayIndex {
                index: 99,
                routing: None,
            }
        );
    }
}
