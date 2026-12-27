use anyhow::Result;
use clap::Parser;
use deckpad_audio::{CpalBackend, default_backend};
use deckpad_core::config::{default_config_path, AppConfig};
use deckpad_core::ipc::default_ipc_endpoint;
use deckpad_core::library::{DeckStore, SoundLibrary};
use deckpad_daemon::deck_hw::poll_physical_decks;
use deckpad_daemon::global_hotkeys::GlobalHotkeyService;
use deckpad_daemon::ipc_server::{serve_ipc, serve_remote_control};
use deckpad_daemon::ptt::{default_ptt_driver, is_platform_ptt_supported};
use deckpad_daemon::remote_control::default_remote_control_endpoint;
use deckpad_daemon::state::DaemonState;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "deckpad-daemon", about = "Headless DeckPad daemon")]
struct Cli {
    /// Initialize configuration/runtime, log the summary, and exit without binding endpoints.
    #[arg(long)]
    check: bool,
    /// Start the audio backend, log the daemon summary once, and exit without binding endpoints.
    #[arg(long)]
    once: bool,
    /// Path to config.toml (defaults to the platform config path, or defaults if missing).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Native DeckPad IPC endpoint override (Windows Named Pipe or Unix socket path).
    #[arg(long)]
    ipc_endpoint: Option<String>,
    /// Soundpad Remote Control compatibility endpoint override.
    #[arg(long)]
    remote_control_endpoint: Option<String>,
    /// Path to a Soundpad `.spl` soundlist to load on startup.
    #[arg(long)]
    soundlist: Option<PathBuf>,
    /// Disable the Soundpad Remote Control compatibility endpoint.
    #[arg(long)]
    no_remote_control: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "deckpad_daemon=info".into()),
        )
        .init();

    let cli = Cli::parse();

    let config_path = cli.config.clone().or_else(default_config_path);
    let config = match &config_path {
        Some(path) => AppConfig::load_or_default(path)?,
        None => AppConfig::default(),
    };
    let config_rc_enabled = config.compatibility.soundpad_remote_control_enabled;

    let library = match &cli.soundlist {
        Some(path) => Some(SoundLibrary::load_spl_file(path)?),
        None => SoundLibrary::default_library_path()
            .filter(|path| path.is_file())
            .and_then(|path| match SoundLibrary::load_json(&path) {
                Ok(library) => {
                    info!(
                        path = %path.display(),
                        sounds = library.sounds.len(),
                        categories = library.categories.len(),
                        "loaded default sound library"
                    );
                    Some(library)
                }
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to load default sound library; continuing with empty library"
                    );
                    None
                }
            }),
    };

    let decks_path = DeckStore::default_decks_path();
    let deck_store = decks_path
        .as_ref()
        .filter(|path| path.is_file())
        .map(|path| match DeckStore::load_from_file(path) {
            Ok(store) => {
                info!(
                    path = %path.display(),
                    profiles = store.profiles.len(),
                    "loaded deck store"
                );
                store
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load deck store; continuing with defaults"
                );
                DeckStore::default()
            }
        })
        .unwrap_or_default();

    let mut audio = default_backend();
    audio.start()?;

    let mut state = match library {
        Some(library) => DaemonState::with_library(config, library.sounds, library.categories),
        None => DaemonState::new(config),
    };
    state.install_deck_store(deck_store);
    state.decks_path = decks_path;
    state.backend_name = audio.name().to_string();
    state.config_path = config_path;
    state.library_path = SoundLibrary::default_library_path();
    state.recordings_dir = state
        .library_path
        .as_deref()
        .and_then(|path| path.parent())
        .map(|dir| dir.join("recordings"));
    state.recorder_use_hardware = true;

    // Attach the live Stream Deck .sdPlugin WebSocket host.
    match deckpad_daemon::plugin_bridge::LivePluginRuntime::start_default() {
        Ok(runtime) => {
            let port = runtime.port();
            let count = deckpad_daemon::plugin_bridge::PluginRuntime::list_plugins(&runtime).len();
            state.set_plugin_runtime(Box::new(runtime));
            info!(port, plugins = count, "Stream Deck .sdPlugin WebSocket host started");
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to start Stream Deck .sdPlugin WebSocket host");
        }
    }

    // Install the platform PTT driver (inert unless a PTT key is configured).
    if is_platform_ptt_supported() {
        state.set_ptt_driver(default_ptt_driver());
        if state.ptt.key().is_some() {
            info!(vk = ?state.ptt.key(), "automatic PTT key injection enabled");
        }
    } else if state.ptt.key().is_some() {
        tracing::warn!("automatic PTT key injection is not supported on this platform");
    }

    info!(
        backend = audio.name(),
        soundpad_rc = config_rc_enabled,
        sounds = state.sounds.len(),
        categories = state.categories.len(),
        connected_decks = state.decks.list_decks().len(),
        deck_profiles = state.deck_store.profiles.len(),
        "deckpad-daemon initialized"
    );

    if cli.check || cli.once {
        let ipc_endpoint = cli.ipc_endpoint.clone().unwrap_or_else(default_ipc_endpoint);
        let rc_endpoint = cli
            .remote_control_endpoint
            .clone()
            .unwrap_or_else(default_remote_control_endpoint);
        info!(
            sounds = state.sounds.len(),
            categories = state.categories.len(),
            ipc_endpoint = %ipc_endpoint,
            remote_control_enabled = rc_enabled(config_rc_enabled, &cli),
            remote_control_endpoint = %rc_endpoint,
            "deckpad-daemon check complete"
        );
        audio.stop()?;
        return Ok(());
    }

    match state.refresh_physical_decks() {
        Ok(connected) if !connected.is_empty() => {
            info!(decks = ?connected, "connected physical Stream Decks");
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(error = %err, "physical Stream Deck discovery failed"),
    }
    let (physical_decks, elgato_running) = state.list_physical_decks();
    for deck in &physical_decks {
        info!(
            id = %deck.id,
            name = %deck.name,
            kind = ?deck.kind,
            serial = ?deck.serial,
            "discovered physical Stream Deck"
        );
    }
    info!(
        decks = physical_decks.len(),
        elgato_software_running = elgato_running,
        "Stream Deck hardware scan complete"
    );
    if elgato_running {
        tracing::warn!(
            "Elgato Stream Deck software is running; it may conflict with direct HID access"
        );
    }

    let output_backend = Arc::new(Mutex::new(CpalBackend::new()));
    state.cpal_backend = Some(Arc::clone(&output_backend));
    match state.configure_mic_sink() {
        Ok(mode) => info!(mic_injection = ?mode, "microphone injection sink configured"),
        Err(err) => tracing::warn!(
            error = %err,
            "microphone injection sink unavailable; continuing with speaker-only playback"
        ),
    }
    let output_device = state.config.audio.output_device.clone();
    let stream_result = output_backend
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .start_playback_stream_for_device(
            Arc::clone(&state.playback_engine),
            output_device.as_deref(),
        );
    match stream_result {
        Ok(()) => {
            state.record_audio_stream_result(Ok(()));
            info!("live speaker playback stream started");
        }
        Err(err) => {
            let message = err.to_string();
            state.record_audio_stream_result(Err(message.clone()));
            tracing::warn!(
                error = %message,
                "speaker output unavailable; continuing without live playback"
            );
        }
    }

    let state = Arc::new(Mutex::new(state));

    let mut global_hotkeys = match GlobalHotkeyService::start_default(Arc::clone(&state)) {
        Ok(service) => {
            info!("OS global hotkey listener started");
            Some(service)
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "OS global hotkey listener unavailable; continuing without global hotkeys"
            );
            None
        }
    };

    let poll_state = Arc::clone(&state);
    std::thread::spawn(move || poll_physical_decks(poll_state));

    if rc_enabled(config_rc_enabled, &cli) {
        let endpoint = cli
            .remote_control_endpoint
            .clone()
            .unwrap_or_else(default_remote_control_endpoint);
        let rc_state = Arc::clone(&state);
        std::thread::spawn(move || {
            info!(endpoint = %endpoint, "starting Soundpad Remote Control compatibility endpoint");
            if let Err(err) = serve_remote_control(&endpoint, rc_state) {
                tracing::warn!(
                    endpoint = %endpoint,
                    error = %err,
                    "remote control endpoint unavailable; continuing without it"
                );
            }
        });
    }

    let ipc_endpoint = cli.ipc_endpoint.unwrap_or_else(default_ipc_endpoint);
    info!(endpoint = %ipc_endpoint, "listening for native DeckPad IPC");
    let serve_result = serve_ipc(&ipc_endpoint, state);
    if let Some(service) = global_hotkeys.as_mut() {
        service.shutdown();
    }
    output_backend
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .stop_playback_stream();
    audio.stop()?;
    serve_result?;
    Ok(())
}

fn rc_enabled(config_enabled: bool, cli: &Cli) -> bool {
    !cli.no_remote_control && (config_enabled || cli.remote_control_endpoint.is_some())
}
