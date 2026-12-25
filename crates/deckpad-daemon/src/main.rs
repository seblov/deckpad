use anyhow::Result;
use deckpad_audio::default_backend;
use deckpad_core::config::AppConfig;
use deckpad_streamdeck::DeckManager;
use tracing::info;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "deckpad_daemon=info".into()),
        )
        .init();

    let config = AppConfig::default();
    let mut audio = default_backend();
    let decks = DeckManager::new();

    audio.start()?;
    info!(
        backend = audio.name(),
        soundpad_rc = config.compatibility.soundpad_remote_control_enabled,
        connected_decks = decks.list_decks().len(),
        "deckpad-daemon initialized (baseline scaffold)"
    );
    audio.stop()?;

    Ok(())
}
