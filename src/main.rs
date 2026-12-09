mod config;
mod emerge;
mod error;
mod paths;
mod runner;
mod state;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Update notifier and helper for Gentoo Linux (Portage + Flatpak).
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Report pending updates without changing anything.
    Check,
    /// Sync the Portage repositories (root only; used by the systemd timer).
    Sync,
    /// Show unread Gentoo news in a pager.
    News,
    /// Interactive full system update.
    Update,
    /// Remove old distfiles, binary packages and unused Flatpak runtimes.
    Clean,
    /// One-screen summary of the update state.
    Status,
    /// Tray applet.
    Tray,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result: error::Result<()> = Err(error::Error::Other(format!(
        "{:?} is not implemented yet",
        cli.command
    )));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gentoo-update: {e}");
            ExitCode::FAILURE
        }
    }
}
