use anyhow::Result;
use clap::{Parser, Subcommand};
use deckpad_core::ipc::DaemonCommand;

#[derive(Debug, Parser)]
#[command(name = "deckpad", about = "CLI client for deckpad-daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Query daemon status.
    Status,
    /// Play a sound by 1-based Soundpad-compatible index.
    Play { index: u32 },
    /// Stop all playing sounds.
    Stop,
    /// Toggle pause on active playback.
    Pause,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let msg = match cli.command {
        Command::Status => DaemonCommand::GetStatus,
        Command::Play { index } => DaemonCommand::PlayIndex {
            index,
            routing: None,
        },
        Command::Stop => DaemonCommand::StopAll,
        Command::Pause => DaemonCommand::TogglePause,
    };

    println!("{}", serde_json::to_string_pretty(&msg)?);
    Ok(())
}
