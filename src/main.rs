mod check;
mod config;
mod emerge;
mod error;
mod notify;
mod paths;
mod report;
mod runner;
mod services;
mod state;
mod system;
mod terminal;
mod tray;
mod ui;
mod update;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::config::Config;
use crate::error::Result;
use crate::runner::{CommandRunner, SystemRunner};
use crate::state::State;

/// Update notifier and helper for Gentoo Linux (Portage + Flatpak).
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// Keep the terminal window open at the end (used by the tray).
    #[arg(long, global = true, hide = true)]
    hold: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Report pending updates without changing anything.
    Check {
        /// Only write the state file; print nothing unless a probe fails.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Show the result of the last check (in a pager on a terminal).
    List,
    /// Sync the Portage repositories (root only; used by the systemd timer).
    Sync,
    /// Show unread Gentoo news in a pager.
    News,
    /// Interactive full system update.
    Update {
        /// Print every command that would run instead of running it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove old distfiles, binary packages and unused Flatpak runtimes.
    Clean {
        /// Print every command that would run instead of running it.
        #[arg(long)]
        dry_run: bool,
    },
    /// One-screen summary of the update state.
    Status,
    /// Tray applet.
    Tray,
    /// Print processes that map deleted files, as JSON (used by `update`,
    /// through sudo, to see system processes).
    #[command(hide = true)]
    ScanDeleted,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("gentoo-update: {e}");
            ExitCode::FAILURE
        }
    };
    if cli.hold {
        ui::wait_for_enter();
    }
    code
}

fn load_config() -> Result<Config> {
    Config::load_or_create(&paths::config_file())
}

fn run(cli: &Cli) -> Result<ExitCode> {
    let runner = SystemRunner;
    match &cli.command {
        Command::Check { quiet } => cmd_check(&runner, *quiet),
        Command::List => {
            let st = State::load(&paths::state_file())?.unwrap_or_default();
            ui::page(&runner, &report::pending(&st))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Tray => tray::run().map(|()| ExitCode::SUCCESS),
        Command::Update { dry_run } => cmd_update(&runner, *dry_run),
        Command::ScanDeleted => {
            let scan = services::scan(std::path::Path::new("/proc"));
            let json = serde_json::to_string(&scan)
                .map_err(|e| error::Error::Other(format!("cannot encode scan: {e}")))?;
            println!("{json}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(error::Error::Other(format!(
            "{other:?} is not implemented yet"
        ))),
    }
}

/// Exit status 0 when every probe ran, 1 when at least one failed (the
/// state file is written either way).
fn cmd_check(r: &dyn CommandRunner, quiet: bool) -> Result<ExitCode> {
    let cfg = load_config()?;
    let path = paths::state_file();
    // A corrupt state file must not stop a fresh check from replacing it.
    let previous = State::load(&path).ok().flatten();
    if !quiet {
        println!("Checking for updates (this can take a minute)...");
    }
    let st = check::run(r, &cfg, previous.as_ref());
    st.save(&path)?;
    if !quiet {
        print!("{}", report::pending(&st));
    } else {
        for e in &st.errors {
            eprintln!("gentoo-update: {e}");
        }
    }
    Ok(if st.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn self_exe() -> Result<String> {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .map_err(|e| error::Error::Other(format!("cannot find own executable: {e}")))
}

fn cmd_update(r: &dyn CommandRunner, dry_run: bool) -> Result<ExitCode> {
    if system::effective_uid() == Some(0) {
        return Err(error::Error::Other(
            "run `update` as your normal user: privileged steps use sudo and are shown before they run"
                .into(),
        ));
    }
    let cfg = load_config()?;
    let ctx = update::Ctx {
        r,
        cfg: &cfg,
        prompt: &update::TerminalPrompt,
        paths: system::SysPaths::default(),
        dry_run,
        exe: self_exe()?,
        state_path: paths::state_file(),
    };
    let out = update::run(&ctx)?;
    if !dry_run && !out.stopped_early {
        ui::heading("Refreshing the update status");
        let path = paths::state_file();
        let previous = State::load(&path).ok().flatten();
        let st = check::run(r, &cfg, previous.as_ref());
        st.save(&path)?;
        let left = st.pending_total();
        ui::info(&if left == 0 {
            "Everything is up to date.".to_string()
        } else {
            format!("{left} update(s) still pending (see `gentoo-update list`).")
        });
    }
    Ok(if out.stopped_early {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
