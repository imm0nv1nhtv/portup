//! `tray`: StatusNotifierItem applet.
//!
//! The tray never changes the system. It reads `state.json`, runs
//! `gentoo-update check` as the user on a timer, and opens a terminal for
//! everything interactive. The state file is polled every couple of seconds
//! (a cheap `stat`), so results written by the CLI show up right away.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::icon::{self, Badge, Style};
use crate::notify::{self, Notice, Notified};
use crate::runner::{Cmd, CommandRunner, SystemRunner};
use crate::state::{State, format_time};
use crate::{paths, terminal};

const POLL: Duration = Duration::from_secs(2);
/// Wait a little after login before the first check, so the session starts
/// without emerge competing for CPU.
const STARTUP_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appearance {
    /// Breeze icon name, used only if the logo icon cannot be rendered.
    pub icon: &'static str,
    /// Badge drawn on the Gentoo logo.
    pub badge: Badge,
    pub title: String,
    /// Tooltip body; Plasma accepts a small HTML subset.
    pub description: String,
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Icon and tooltip for the current situation. Priority, highest first:
/// security advisory, failed check, unread news, updates (with "needs
/// attention" shown as high), up to date.
pub fn appearance(st: Option<&State>, failure: Option<&str>, checking: bool) -> Appearance {
    let mut lines: Vec<String> = Vec::new();
    if checking {
        lines.push("<i>Checking for updates…</i>".into());
    }
    if let Some(f) = failure {
        lines.push(format!("Check failed: {}", escape(f)));
    }

    let Some(st) = st else {
        if failure.is_none() && !checking {
            lines.push("No check has run yet.".into());
        }
        let badge = if failure.is_some() {
            Badge::Error
        } else if checking {
            Badge::Checking
        } else {
            Badge::None
        };
        return Appearance {
            badge,
            icon: if failure.is_some() {
                "dialog-error"
            } else {
                "update-none"
            },
            title: "Gentoo updates".into(),
            description: lines.join("<br/>"),
        };
    };

    let c = st.counts();
    if c.total() > 0 {
        let mut parts = vec![format!("{} upgrade(s)", c.upgrades)];
        if c.new > 0 {
            parts.push(format!("{} new", c.new));
        }
        parts.push(format!("{} rebuild(s)", c.rebuilds));
        if c.downgrades > 0 {
            parts.push(format!("{} downgrade(s)", c.downgrades));
        }
        lines.push(format!("Portage: {}", parts.join(", ")));
    } else {
        lines.push("Portage: up to date".into());
    }
    if !st.attention.is_empty() {
        lines.push(format!(
            "<b>Needs attention:</b> {} issue(s) emerge cannot solve",
            st.attention.len()
        ));
    }
    lines.push(format!("Flatpak: {} update(s)", st.flatpak.len()));
    lines.push(format!("News: {} unread", st.news.unread));
    lines.push(format!("GLSAs: {}", st.glsa.len()));
    if !st.config_updates.is_empty() {
        lines.push(format!(
            "Config files to merge: {}",
            st.config_updates.len()
        ));
    }
    for e in &st.errors {
        let first = e.lines().next().unwrap_or(e);
        lines.push(format!("⚠ {}", escape(first)));
    }
    if let Some(t) = st.checked_at {
        lines.push(format!("Last check: {}", format_time(t)));
    }

    let portage_failed = st.errors.iter().any(|e| e.starts_with("Portage:"));
    let total = st.pending_total();
    let (icon, title) = if !st.glsa.is_empty() {
        (
            "security-low",
            format!("{} security advisory(ies)", st.glsa.len()),
        )
    } else if failure.is_some() || portage_failed {
        ("dialog-error", "Update check failed".to_string())
    } else if st.news.unread > 0 {
        (
            "view-pim-news",
            format!("{} unread news item(s)", st.news.unread),
        )
    } else if !st.attention.is_empty() {
        ("update-high", format!("{total} update(s), needs attention"))
    } else if total > 0 {
        ("update-low", format!("{total} update(s) available"))
    } else {
        ("update-none", "System up to date".to_string())
    };
    Appearance {
        icon,
        badge: badge_for(icon, checking),
        title,
        description: lines.join("<br/>"),
    }
}

/// The logo badge matching a state. The "checking" dots only replace the
/// plain logo, never a badge that carries information.
fn badge_for(icon: &str, checking: bool) -> Badge {
    match icon {
        "security-low" => Badge::Security,
        "dialog-error" => Badge::Error,
        "view-pim-news" => Badge::News,
        "update-high" => Badge::Attention,
        "update-low" => Badge::Updates,
        _ if checking => Badge::Checking,
        _ => Badge::None,
    }
}

enum Msg {
    CheckNow,
    CheckFinished(std::result::Result<(), String>),
    Quit,
}

struct UpdateTray {
    view: Appearance,
    /// Rendered logo icons for the current view; empty if rendering failed.
    pixmaps: Vec<ksni::Icon>,
    checking: bool,
    exe: String,
    tx: Sender<Msg>,
}

/// Subcommands opened in a terminal from the tray.
fn open_in_terminal(exe: &str, sub: &str) {
    let cfg = Config::load_or_create(&paths::config_file()).unwrap_or_default();
    let path = std::env::var("PATH").ok();
    let term_env = std::env::var("TERMINAL").ok();
    let Some(mut cmd) = terminal::command(
        &cfg,
        term_env.as_deref(),
        path.as_deref(),
        exe,
        &["--hold", sub],
    ) else {
        show_notice(&Notice {
            summary: "No terminal found".into(),
            body: format!(
                "Install Konsole, set `terminal` in {}, or set $TERMINAL.",
                paths::config_file().display()
            ),
            icon: "dialog-error",
        });
        return;
    };
    // Lets the compositor focus the new window on Wayland.
    if let Some(token) = ksni::current_xdg_activation_token() {
        cmd = cmd.env("XDG_ACTIVATION_TOKEN", token);
    }
    if let Err(e) = SystemRunner.spawn_detached(&cmd) {
        show_notice(&Notice {
            summary: "Could not open a terminal".into(),
            body: e.to_string(),
            icon: "dialog-error",
        });
    }
}

fn open_config() {
    let path = paths::config_file();
    // Make sure there is a file to open.
    let _ = Config::load_or_create(&path);
    let cmd = Cmd::new("xdg-open").arg(path.display().to_string());
    if let Err(e) = SystemRunner.spawn_detached(&cmd) {
        show_notice(&Notice {
            summary: "Could not open the config file".into(),
            body: e.to_string(),
            icon: "dialog-error",
        });
    }
}

fn show_notice(n: &Notice) {
    let _ = notify_rust::Notification::new()
        .appname("gentoo-update")
        .summary(&n.summary)
        .body(&n.body)
        .icon(n.icon)
        .show();
}

/// Update notifications get an "Update now" button that opens the terminal.
fn show_update_notice(n: Notice, exe: String) {
    std::thread::spawn(move || {
        let shown = notify_rust::Notification::new()
            .appname("gentoo-update")
            .summary(&n.summary)
            .body(&n.body)
            .icon(n.icon)
            .action("update", "Update now")
            .show();
        if let Ok(handle) = shown {
            handle.wait_for_action(|action| {
                if action == "update" {
                    open_in_terminal(&exe, "update");
                }
            });
        }
    });
}

fn item(
    label: &str,
    icon: &str,
    enabled: bool,
    f: impl Fn(&mut UpdateTray) + Send + 'static,
) -> MenuItem<UpdateTray> {
    StandardItem {
        label: label.into(),
        icon_name: icon.into(),
        enabled,
        activate: Box::new(f),
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for UpdateTray {
    fn id(&self) -> String {
        paths::APP.into()
    }

    fn title(&self) -> String {
        "Gentoo updates".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::SystemServices
    }

    // Hosts prefer a non-empty icon name over pixmaps, so the Breeze name
    // is only given when the logo could not be rendered.
    fn icon_name(&self) -> String {
        if self.pixmaps.is_empty() {
            self.view.icon.into()
        } else {
            String::new()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.pixmaps.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_name: self.icon_name(),
            icon_pixmap: self.pixmaps.clone(),
            title: self.view.title.clone(),
            description: self.view.description.clone(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open_in_terminal(&self.exe, "update");
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            item("Update now…", "system-software-update", true, |t| {
                open_in_terminal(&t.exe, "update")
            }),
            item(
                if self.checking {
                    "Checking…"
                } else {
                    "Check now"
                },
                "view-refresh",
                !self.checking,
                |t| {
                    let _ = t.tx.send(Msg::CheckNow);
                },
            ),
            item("Show pending list", "view-list-text", true, |t| {
                open_in_terminal(&t.exe, "list")
            }),
            item("Read news", "view-pim-news", true, |t| {
                open_in_terminal(&t.exe, "news")
            }),
            item("Clean caches…", "edit-clear-history", true, |t| {
                open_in_terminal(&t.exe, "clean")
            }),
            MenuItem::Separator,
            item("Open config", "document-edit", true, |_| open_config()),
            item("Quit", "application-exit", true, |t| {
                let _ = t.tx.send(Msg::Quit);
            }),
        ]
    }
}

fn mtime(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn spawn_check(exe: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let cmd = Cmd::new(exe).args(["check", "--quiet"]);
        let result = match SystemRunner.output(&cmd) {
            Ok(out) if out.success() => Ok(()),
            // The failure details are in the state file; only a missing or
            // crashing binary needs reporting from here.
            Ok(out) if out.code == Some(1) => Ok(()),
            Ok(out) => Err(out
                .check(&cmd)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()),
            Err(e) => Err(e.to_string()),
        };
        let _ = tx.send(Msg::CheckFinished(result));
    });
}

/// Only one tray per user session: the systemd user unit and the XDG
/// autostart entry could otherwise both start one. The lock is released
/// when the process exits.
fn single_instance() -> Result<Option<std::fs::File>> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(paths::state_dir);
    std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    let path = dir.join("gentoo-update-tray.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| Error::io(&path, e))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(Error::io(&path, e)),
    }
}

pub fn run() -> Result<()> {
    let Some(_lock) = single_instance()? else {
        eprintln!("gentoo-update: the tray is already running");
        return Ok(());
    };
    let exe: PathBuf = std::env::current_exe()
        .map_err(|e| Error::Other(format!("cannot find own executable: {e}")))?;
    let exe = exe.display().to_string();
    let state_path = paths::state_file();
    let notified_path = paths::notified_file();
    let mut cfg = Config::load_or_create(&paths::config_file())?;

    let (tx, rx) = mpsc::channel::<Msg>();
    let mut state: Option<State> = None;
    let mut failure: Option<String> = None;
    let mut checking = false;

    let mut icons = icon::Cache::default();
    let view = appearance(None, None, false);
    let tray = UpdateTray {
        pixmaps: icons.get(cfg.icon_style, view.badge),
        view,
        checking,
        exe: exe.clone(),
        tx: tx.clone(),
    };
    let handle = tray
        .spawn()
        .map_err(|e| Error::Other(format!("cannot register the tray icon: {e}")))?;

    let interval = |cfg: &Config| Duration::from_secs(cfg.check_interval_minutes.max(5) * 60);
    let mut seen_mtime: Option<SystemTime> = None;
    let mut seen_checked_at: Option<i64> = None;
    let mut next_check = Instant::now() + STARTUP_DELAY;
    let mut first_load = true;
    let config_path = paths::config_file();
    let mut config_mtime = mtime(&config_path);

    loop {
        // Apply config edits (icon style, interval...) as soon as they are
        // saved. A file that does not parse keeps the previous settings.
        let cm = mtime(&config_path);
        if cm != config_mtime {
            config_mtime = cm;
            match Config::load_or_create(&config_path) {
                Ok(new) => {
                    cfg = new;
                    refresh(
                        &handle,
                        &mut icons,
                        cfg.icon_style,
                        state.as_ref(),
                        failure.as_deref(),
                        checking,
                    );
                }
                Err(e) => show_notice(&Notice {
                    summary: "Config not applied".into(),
                    body: e.to_string(),
                    icon: "dialog-error",
                }),
            }
        }

        // Pick up changes to the state file (from us or the CLI).
        let m = mtime(&state_path);
        if m != seen_mtime || first_load {
            seen_mtime = m;
            match State::load(&state_path) {
                Ok(s) => {
                    if let Some(s) = &s {
                        if s.checked_at != seen_checked_at {
                            seen_checked_at = s.checked_at;
                            announce(s, &cfg, &notified_path, &exe);
                        }
                        // Schedule the next check relative to the last one,
                        // whoever ran it.
                        if let Some(t) = s.checked_at {
                            let age = (crate::state::now() - t).max(0) as u64;
                            let remaining = interval(&cfg).saturating_sub(Duration::from_secs(age));
                            let min = if first_load {
                                STARTUP_DELAY
                            } else {
                                Duration::ZERO
                            };
                            next_check = Instant::now() + remaining.max(min);
                        }
                    }
                    state = s;
                }
                Err(e) => failure = Some(e.to_string()),
            }
            first_load = false;
            refresh(
                &handle,
                &mut icons,
                cfg.icon_style,
                state.as_ref(),
                failure.as_deref(),
                checking,
            );
        }

        if !checking && Instant::now() >= next_check {
            let _ = tx.send(Msg::CheckNow);
        }

        match rx.recv_timeout(POLL) {
            Ok(Msg::CheckNow) if !checking => {
                checking = true;
                cfg = Config::load_or_create(&paths::config_file()).unwrap_or(cfg);
                next_check = Instant::now() + interval(&cfg);
                spawn_check(exe.clone(), tx.clone());
                refresh(
                    &handle,
                    &mut icons,
                    cfg.icon_style,
                    state.as_ref(),
                    failure.as_deref(),
                    checking,
                );
            }
            Ok(Msg::CheckNow) => {}
            Ok(Msg::CheckFinished(result)) => {
                checking = false;
                failure = result.err();
                // Force a reload even if the mtime did not move.
                seen_mtime = None;
                refresh(
                    &handle,
                    &mut icons,
                    cfg.icon_style,
                    state.as_ref(),
                    failure.as_deref(),
                    checking,
                );
            }
            Ok(Msg::Quit) => {
                handle.shutdown().wait();
                return Ok(());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

fn refresh(
    handle: &ksni::blocking::Handle<UpdateTray>,
    icons: &mut icon::Cache,
    style: Style,
    st: Option<&State>,
    failure: Option<&str>,
    checking: bool,
) {
    let view = appearance(st, failure, checking);
    let pixmaps = icons.get(style, view.badge);
    handle.update(move |t| {
        t.view = view;
        t.pixmaps = pixmaps;
        t.checking = checking;
    });
}

fn announce(st: &State, cfg: &Config, path: &std::path::Path, exe: &str) {
    let prev = Notified::load(path);
    let (notices, next) = notify::decide(&prev, st, &cfg.notify);
    if next != prev {
        let _ = next.save(path);
    }
    for n in notices {
        if n.icon == "update-low" {
            show_update_notice(n, exe.to_string());
        } else {
            show_notice(&n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emerge::{Attention, AttentionKind, ChangeKind, PackageChange};
    use crate::state::{Advisory, News};

    fn one_update() -> State {
        State {
            portage: vec![PackageChange {
                kind: ChangeKind::Rebuild,
                package: "a/b".into(),
                new_version: "1".into(),
                old_version: None,
                slot: None,
                repo: None,
                is_bin: false,
                from_binpkg: false,
            }],
            checked_at: Some(crate::state::now()),
            ..Default::default()
        }
    }

    #[test]
    fn icon_priorities() {
        let mut st = State::default();
        assert_eq!(appearance(Some(&st), None, false).icon, "update-none");
        st = one_update();
        let a = appearance(Some(&st), None, false);
        assert_eq!(
            (a.icon, a.title.as_str()),
            ("update-low", "1 update(s) available")
        );
        assert!(
            a.description
                .contains("Portage: 0 upgrade(s), 1 rebuild(s)")
        );
        st.attention.push(Attention {
            kind: AttentionKind::Blocker,
            detail: "x".into(),
        });
        assert_eq!(appearance(Some(&st), None, false).icon, "update-high");
        st.news = News {
            unread: 2,
            titles: vec![],
        };
        assert_eq!(appearance(Some(&st), None, false).icon, "view-pim-news");
        st.errors.push("Portage: `emerge` failed".into());
        assert_eq!(appearance(Some(&st), None, false).icon, "dialog-error");
        st.glsa.push(Advisory {
            id: "1".into(),
            title: "t".into(),
            packages: vec![],
        });
        assert_eq!(appearance(Some(&st), None, false).icon, "security-low");
    }

    #[test]
    fn flatpak_only_failure_is_a_warning_not_an_error_icon() {
        let mut st = one_update();
        st.errors.push("Flatpak: no network".into());
        let a = appearance(Some(&st), None, false);
        assert_eq!(a.icon, "update-low");
        assert!(a.description.contains("⚠ Flatpak: no network"));
    }

    #[test]
    fn no_state_and_failures() {
        assert_eq!(appearance(None, None, false).icon, "update-none");
        let a = appearance(None, Some("<boom>"), false);
        assert_eq!(a.icon, "dialog-error");
        assert!(a.description.contains("&lt;boom&gt;"));
        assert!(
            appearance(None, None, true)
                .description
                .contains("Checking")
        );
    }
}
