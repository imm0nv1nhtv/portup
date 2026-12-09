mod check;
mod clean;
mod config;
mod emerge;
mod error;
mod icon;
mod news;
mod notify;
mod paths;
mod report;
mod runner;
mod services;
mod state;
mod status;
mod system;
mod terminal;
mod tray;
mod ui;
mod update;

use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::runner::{Cmd, CommandRunner, Elevate, SystemRunner};
use crate::state::State;

/// Update notifier and helper for Gentoo Linux (Portage + Flatpak).
///
/// Without a command, runs the full interactive update (`portup update`).
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// Keep the terminal window open at the end (used by the tray).
    #[arg(long, global = true, hide = true)]
    hold: bool,
    /// Print every external command before it runs.
    #[arg(short = 'D', long, global = true)]
    debug: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Report pending updates without changing anything.
    Check {
        /// Only write the state file; print nothing unless a probe fails.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Show the result of the last check (exit code 7 when nothing is pending).
    List,
    /// Sync the Portage repositories (root only; used by the systemd timer).
    Sync,
    /// List recent Gentoo news and read items by number.
    News {
        /// How many recent items to list (default: news_count in the config).
        count: Option<usize>,
    },
    /// Interactive full system update (the default command).
    Update {
        /// Print every command that would run instead of running it.
        #[arg(long)]
        dry_run: bool,
        /// Also rebuild live (-9999) packages (@live-rebuild).
        #[arg(short, long)]
        live: bool,
    },
    /// Remove old distfiles, binary packages and unused Flatpak runtimes.
    Clean {
        /// Print every command that would run instead of running it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Find services still using replaced libraries and offer to restart them.
    Services,
    /// One-screen summary of the update state.
    Status,
    /// Show, edit or (re)create the configuration file.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Tray applet.
    Tray {
        /// Start the tray at every login (enables the systemd user unit).
        #[arg(long)]
        enable: bool,
    },
    /// Print a shell completion script.
    Completions { shell: clap_complete::Shell },
    /// Print the man page (roff).
    #[command(hide = true)]
    Man,
    /// Print processes that map deleted files, as JSON (used by `update`,
    /// through sudo, to see system processes).
    #[command(hide = true)]
    ScanDeleted,
}

#[derive(Subcommand, Debug)]
enum ConfigAction {
    /// Print the configuration file.
    Show,
    /// Open the configuration file in $VISUAL or $EDITOR.
    Edit,
    /// Write the commented default configuration file.
    Gen {
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.debug {
        runner::DEBUG.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let code = match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("portup: {e}");
            ExitCode::FAILURE
        }
    };
    if cli.hold {
        ui::wait_for_enter();
    }
    code
}

/// Load the config and apply its colour setting.
fn load_config() -> Result<Config> {
    let cfg = Config::load_or_create(&paths::config_file())?;
    ui::init_color(cfg.color);
    Ok(cfg)
}

fn run(cli: &Cli) -> Result<ExitCode> {
    let runner = SystemRunner;
    let update = Command::Update {
        dry_run: false,
        live: false,
    };
    match cli.command.as_ref().unwrap_or(&update) {
        Command::Check { quiet } => cmd_check(&runner, *quiet),
        Command::List => {
            load_config()?;
            let st = State::load(&paths::state_file())?.unwrap_or_default();
            ui::page(&runner, &report::pending(&st))?;
            // Like Arch-Update: 7 means nothing to update.
            Ok(if st.pending_total() == 0 && st.attention.is_empty() {
                ExitCode::from(7)
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::Tray { enable: false } => tray::run().map(|()| ExitCode::SUCCESS),
        Command::Tray { enable: true } => {
            let cmd =
                Cmd::new("systemctl").args(["--user", "enable", "--now", "portup-tray.service"]);
            ui::show_cmd(&cmd);
            Ok(match runner.interactive(&cmd)? {
                Some(0) => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            })
        }
        Command::Update { dry_run, live } => cmd_update(&runner, *dry_run, *live),
        Command::Clean { dry_run } => cmd_clean(&runner, *dry_run),
        Command::Services => cmd_services(&runner),
        Command::Status => {
            let st = State::load(&paths::state_file())?;
            let timer = status::timer_status(&runner);
            print!(
                "{}",
                status::render(st.as_ref(), &system::SysPaths::default(), &timer)
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::News { count } => cmd_news(&runner, *count),
        Command::Sync => cmd_sync(&runner),
        Command::Config { action } => cmd_config(&runner, action),
        Command::Completions { shell } => {
            clap_complete::generate(
                *shell,
                &mut Cli::command(),
                paths::APP,
                &mut std::io::stdout(),
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Man => {
            clap_mangen::Man::new(Cli::command())
                .render(&mut std::io::stdout())
                .map_err(|e| Error::Other(format!("cannot write the man page: {e}")))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::ScanDeleted => {
            let scan = services::scan(std::path::Path::new("/proc"));
            let json = serde_json::to_string(&scan)
                .map_err(|e| Error::Other(format!("cannot encode scan: {e}")))?;
            println!("{json}");
            Ok(ExitCode::SUCCESS)
        }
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
            eprintln!("portup: {e}");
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
        .map_err(|e| Error::Other(format!("cannot find own executable: {e}")))
}

fn refuse_root(what: &str) -> Result<()> {
    if system::effective_uid() == Some(0) {
        return Err(Error::Other(format!(
            "run `{what}` as your normal user: privileged steps use sudo (or doas, run0) and are shown before they run"
        )));
    }
    Ok(())
}

/// The privilege tool. In a dry run nothing is elevated, so a missing tool
/// only matters for a real run.
fn elevate(cfg: &Config, dry_run: bool) -> Result<Elevate> {
    let path = std::env::var("PATH").ok();
    match Elevate::detect(cfg.privilege_command.as_deref(), path.as_deref()) {
        Ok(e) => Ok(e),
        Err(_) if dry_run => Ok(Elevate::Sudo),
        Err(e) => Err(Error::Other(e)),
    }
}

fn make_ctx<'a>(
    r: &'a dyn CommandRunner,
    cfg: &'a Config,
    dry_run: bool,
    live: bool,
) -> Result<update::Ctx<'a>> {
    Ok(update::Ctx {
        r,
        cfg,
        prompt: &update::TerminalPrompt,
        paths: system::SysPaths::default(),
        dry_run,
        exe: self_exe()?,
        state_path: paths::state_file(),
        elevate: elevate(cfg, dry_run)?,
        live,
    })
}

fn cmd_update(r: &dyn CommandRunner, dry_run: bool, live: bool) -> Result<ExitCode> {
    refuse_root("update")?;
    let cfg = load_config()?;
    let ctx = make_ctx(r, &cfg, dry_run, live)?;
    // Held until the end of the update.
    let _lock = if dry_run {
        None
    } else {
        match update::lock(&paths::runtime_dir().join("portup-update.lock"), ctx.prompt)? {
            update::Lock::Declined => {
                return Ok(ExitCode::from(update::Stop::Locked.exit_code()));
            }
            l => Some(l),
        }
    };
    let out = update::run(&ctx)?;
    if out.rebooting {
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(stop) = out.stop {
        return Ok(ExitCode::from(stop.exit_code()));
    }
    if !dry_run {
        ui::heading("Refreshing the update status");
        let path = paths::state_file();
        let previous = State::load(&path).ok().flatten();
        let st = check::run(r, &cfg, previous.as_ref());
        st.save(&path)?;
        let left = st.pending_total();
        ui::info(&if left == 0 {
            "Everything is up to date.".to_string()
        } else {
            format!("{left} update(s) still pending (see `portup list`).")
        });
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_clean(r: &dyn CommandRunner, dry_run: bool) -> Result<ExitCode> {
    refuse_root("clean")?;
    let cfg = load_config()?;
    clean::run(&make_ctx(r, &cfg, dry_run, false)?)?;
    Ok(ExitCode::SUCCESS)
}

fn cmd_services(r: &dyn CommandRunner) -> Result<ExitCode> {
    refuse_root("services")?;
    let cfg = load_config()?;
    let ctx = make_ctx(r, &cfg, false, false)?;
    let mut out = update::Outcome::default();
    update::services_step(&ctx, &mut out)?;
    for reason in &out.reboot_reasons {
        ui::warn(&format!("Reboot recommended: {reason}"));
    }
    Ok(ExitCode::SUCCESS)
}

/// List recent news and read the chosen items. `eselect news read` marks
/// them as read, so the tray's news count is refreshed afterwards.
fn cmd_news(r: &dyn CommandRunner, count: Option<usize>) -> Result<ExitCode> {
    let cfg = load_config()?;
    let ctx = make_ctx(r, &cfg, false, false)?;
    news::step(&ctx, news::Mode::Browse, count.unwrap_or(cfg.news_count))?;
    let path = paths::state_file();
    if let Some(mut st) = State::load(&path).ok().flatten() {
        st.news = check::news(r)?;
        st.save(&path)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_config(r: &dyn CommandRunner, action: &ConfigAction) -> Result<ExitCode> {
    let path = paths::config_file();
    match action {
        ConfigAction::Show => {
            let text = std::fs::read_to_string(&path).map_err(|e| Error::io(&path, e))?;
            print!("{text}");
        }
        ConfigAction::Gen { force } => {
            if path.exists() && !force {
                return Err(Error::Other(format!(
                    "{} already exists; add --force to overwrite it",
                    path.display()
                )));
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
            }
            std::fs::write(&path, config::DEFAULT_CONFIG).map_err(|e| Error::io(&path, e))?;
            println!("Wrote {}", path.display());
        }
        ConfigAction::Edit => {
            // Creates the commented file on first use.
            Config::load_or_create(&path)?;
            let editor = editor()
                .ok_or_else(|| Error::Other("no editor found: set $VISUAL or $EDITOR".into()))?;
            let mut words = editor.split_whitespace();
            let program = words.next().unwrap_or("vi");
            let cmd = Cmd::new(program)
                .args(words)
                .arg(path.display().to_string());
            r.interactive(&cmd)?;
            // Say right away if the edit broke the file.
            if let Err(e) = Config::load_or_create(&path) {
                eprintln!("portup: {e}");
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn editor() -> Option<String> {
    let path = std::env::var("PATH").ok();
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.trim().is_empty())
        .or_else(|| {
            ["nano", "vim", "vi"]
                .into_iter()
                .find(|e| terminal::find_in_path(e, path.as_deref()))
                .map(str::to_string)
        })
}

/// Exit code for "must be root" (sysexits EX_NOPERM).
const EX_NOPERM: u8 = 77;

fn cmd_sync(r: &dyn CommandRunner) -> Result<ExitCode> {
    if system::effective_uid() != Some(0) {
        eprintln!(
            "portup sync must run as root. It is meant for the \
portup-sync.timer system unit, which syncs the Portage repositories \
daily without installing anything.\nTo sync by hand: sudo emaint sync -a"
        );
        return Ok(ExitCode::from(EX_NOPERM));
    }
    // Only refreshes the repositories; never installs, updates or removes.
    let cmd = Cmd::new("emaint").args(["sync", "-a"]);
    println!("$ {}", cmd.display());
    match r.interactive(&cmd)? {
        Some(0) => Ok(ExitCode::SUCCESS),
        code => Err(Error::CommandFailed {
            command: cmd.display(),
            code,
            stderr: String::new(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_command_means_update() {
        let cli = Cli::try_parse_from(["portup"]).ok();
        assert!(cli.is_some_and(|c| c.command.is_none()));
        let cli = Cli::try_parse_from(["portup", "-D", "update", "--live"]).ok();
        assert!(cli.is_some_and(
            |c| c.debug && matches!(c.command, Some(Command::Update { live: true, .. }))
        ));
    }
}
