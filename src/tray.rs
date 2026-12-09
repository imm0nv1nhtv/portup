//! `tray`: StatusNotifierItem applet.
//!
//! The tray never changes the system. It reads `state.json`, runs
//! `portup check` as the user on a timer, and opens a terminal for
//! everything interactive. The state file is polled every couple of seconds
//! (a cheap `stat`), so results written by the CLI show up right away.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem, SubMenu};

use crate::config::Config;
use crate::emerge::ChangeKind;
use crate::error::{Error, Result};
use crate::icon::{self, Badge};
use crate::notify::{self, Notice, Notified};
use crate::runner::{Cmd, CommandRunner, SystemRunner};
use crate::state::{State, ago, format_time};
use crate::{paths, terminal};

const POLL: Duration = Duration::from_secs(2);
/// How often the "Last check" / "Next check" menu entries are refreshed.
const TICK: Duration = Duration::from_secs(60);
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
            title: "portup".into(),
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
    /// Pending updates, listed in the menu.
    portage: Vec<Entry>,
    flatpak: Vec<Entry>,
    /// `None` until a check has run.
    checked_at: Option<i64>,
    next_check: SystemTime,
    hide_when_up_to_date: bool,
    per_page: usize,
}

/// What clicking a pending update opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// The HOMEPAGE of the new version's ebuild; the installed version's
    /// when the ebuild is gone.
    Ebuild {
        cpv: String,
        installed: Option<String>,
    },
    Flathub(String),
    None,
}

/// One pending update in the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    pub link: Link,
}

/// Menu entries for the pending updates.
pub fn entries(st: &State) -> (Vec<Entry>, Vec<Entry>) {
    let portage = st
        .portage
        .iter()
        .map(|p| {
            let label = match (&p.old_version, p.kind) {
                (Some(old), _) if old != &p.new_version => {
                    format!("{} {old} → {}", p.package, p.new_version)
                }
                (_, ChangeKind::New) => format!("{} {} (new)", p.package, p.new_version),
                _ => format!("{} {} (rebuild)", p.package, p.new_version),
            };
            Entry {
                label,
                link: Link::Ebuild {
                    cpv: format!("{}-{}", p.package, p.new_version),
                    installed: p.old_version.as_ref().map(|o| format!("{}-{o}", p.package)),
                },
            }
        })
        .collect();
    let flatpak = st
        .flatpak
        .iter()
        .map(|f| Entry {
            label: format!("{} {}", f.application, f.version)
                .trim()
                .to_string(),
            link: if f.origin == "flathub" {
                Link::Flathub(f.application.clone())
            } else {
                Link::None
            },
        })
        .collect();
    (portage, flatpak)
}

/// Menu labels treat "_" as an accelerator marker; "__" shows one "_".
fn label_text(s: &str) -> String {
    s.replace('_', "__")
}

/// The first http(s) URL in a HOMEPAGE value (it may list several).
pub fn first_url(homepage: &str) -> Option<String> {
    homepage
        .split_whitespace()
        .find(|u| u.starts_with("https://") || u.starts_with("http://"))
        .map(str::to_string)
}

fn homepage(cpv: &str, tree: &str) -> Option<String> {
    let cmd = Cmd::new("portageq").args(["metadata", "/", tree, cpv, "HOMEPAGE"]);
    let out = SystemRunner.output(&cmd).ok()?;
    if out.success() {
        first_url(&out.stdout)
    } else {
        None
    }
}

fn open_link(link: Link) {
    // Lets the compositor focus the browser on Wayland; only valid now.
    let token = ksni::current_xdg_activation_token();
    std::thread::spawn(move || {
        let url = match link {
            Link::Ebuild { cpv, installed } => homepage(&cpv, "ebuild")
                .or_else(|| installed.and_then(|c| homepage(&c, "installed"))),
            Link::Flathub(id) => Some(format!("https://flathub.org/apps/{id}")),
            Link::None => None,
        };
        let Some(url) = url else { return };
        let mut cmd = Cmd::new("xdg-open").arg(url);
        if let Some(t) = token {
            cmd = cmd.env("XDG_ACTIVATION_TOKEN", t);
        }
        let _ = SystemRunner.spawn_detached(&cmd);
    });
}

/// One page of entries; the rest go in a nested "Next page" submenu.
fn page(entries: &[Entry], per_page: usize) -> Vec<MenuItem<UpdateTray>> {
    let split = if per_page == 0 {
        entries.len()
    } else {
        per_page.min(entries.len())
    };
    let (here, rest) = entries.split_at(split);
    let mut items: Vec<MenuItem<UpdateTray>> = here
        .iter()
        .map(|e| {
            let link = e.link.clone();
            StandardItem {
                label: label_text(&e.label),
                enabled: e.link != Link::None,
                activate: Box::new(move |_: &mut UpdateTray| open_link(link.clone())),
                ..Default::default()
            }
            .into()
        })
        .collect();
    if !rest.is_empty() {
        items.push(
            SubMenu {
                label: "Next page".into(),
                icon_name: "go-next".into(),
                submenu: page(rest, per_page),
                ..Default::default()
            }
            .into(),
        );
    }
    items
}

fn submenu(label: &str, entries: &[Entry], per_page: usize) -> MenuItem<UpdateTray> {
    SubMenu {
        label: format!("{label} ({})", entries.len()),
        submenu: page(entries, per_page),
        ..Default::default()
    }
    .into()
}

/// "in 5 min", "in 2 h 10 min".
pub fn until(secs: u64) -> String {
    match secs {
        s if s < 60 => "in less than a minute".into(),
        s if s < 3600 => format!("in {} min", s / 60),
        s => format!("in {} h {} min", s / 3600, (s % 3600) / 60),
    }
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
        .appname("portup")
        .summary(&n.summary)
        .body(&n.body)
        .icon(n.icon)
        .show();
}

/// Id of the last "updates available" notification, so the next one
/// replaces it instead of piling up.
static LAST_UPDATE_NOTICE: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);

/// Update notifications get an "Update now" button that opens the terminal.
fn show_update_notice(n: Notice, exe: String) {
    std::thread::spawn(move || {
        let mut note = notify_rust::Notification::new();
        note.appname("portup")
            .summary(&n.summary)
            .body(&n.body)
            .icon(n.icon)
            .action("update", "Update now")
            .action("default", "Update now");
        if let Some(id) = LAST_UPDATE_NOTICE.lock().ok().and_then(|g| *g) {
            note.id(id);
        }
        let shown = note.show();
        if let Ok(handle) = shown {
            if let Ok(mut g) = LAST_UPDATE_NOTICE.lock() {
                *g = Some(handle.id());
            }
            handle.wait_for_action(|action| {
                if action == "update" || action == "default" {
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
        "portup".into()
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

    // "Passive" lets the panel hide the icon (Plasma: "Shown when relevant").
    fn status(&self) -> ksni::Status {
        if self.hide_when_up_to_date && self.view.badge == Badge::None {
            ksni::Status::Passive
        } else {
            ksni::Status::Active
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open_in_terminal(&self.exe, "update");
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu = Vec::new();
        let total = self.portage.len() + self.flatpak.len();
        if total == 0 {
            menu.push(item(
                if self.checked_at.is_some() {
                    "System is up to date"
                } else {
                    "No check has run yet"
                },
                "update-none",
                false,
                |_| {},
            ));
        } else {
            menu.push(item(
                &format!("{total} update(s) available"),
                "update-low",
                true,
                |t| open_in_terminal(&t.exe, "update"),
            ));
            if !self.portage.is_empty() && !self.flatpak.is_empty() {
                let all: Vec<Entry> = self.portage.iter().chain(&self.flatpak).cloned().collect();
                menu.push(submenu("All", &all, self.per_page));
            }
            if !self.portage.is_empty() {
                menu.push(submenu("Portage", &self.portage, self.per_page));
            }
            if !self.flatpak.is_empty() {
                menu.push(submenu("Flatpak", &self.flatpak, self.per_page));
            }
        }
        menu.push(MenuItem::Separator);
        if let Some(t) = self.checked_at {
            menu.push(item(
                &format!("Last check: {}", ago(crate::state::now() - t)),
                "",
                false,
                |_| {},
            ));
        }
        if !self.checking {
            let secs = self
                .next_check
                .duration_since(SystemTime::now())
                .map_or(0, |d| d.as_secs());
            menu.push(item(
                &format!("Next check {}", until(secs)),
                "",
                false,
                |_| {},
            ));
        }
        menu.push(MenuItem::Separator);
        menu.extend([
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
        ]);
        menu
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
    let dir = paths::runtime_dir();
    std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    let path = dir.join("portup-tray.lock");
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
        eprintln!("portup: the tray is already running");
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
    let mut next_check = Instant::now() + STARTUP_DELAY;
    let tray = UpdateTray {
        pixmaps: icons.get(cfg.icon_style, view.badge),
        view,
        checking,
        exe: exe.clone(),
        tx: tx.clone(),
        portage: Vec::new(),
        flatpak: Vec::new(),
        checked_at: None,
        next_check: wall_clock(next_check),
        hide_when_up_to_date: cfg.tray_hide_when_up_to_date,
        per_page: cfg.tray_updates_per_page,
    };
    let handle = tray
        .spawn()
        .map_err(|e| Error::Other(format!("cannot register the tray icon: {e}")))?;

    let interval = |cfg: &Config| Duration::from_secs(cfg.check_interval_minutes.max(5) * 60);
    let mut seen_mtime: Option<SystemTime> = None;
    let mut seen_checked_at: Option<i64> = None;
    let mut first_load = true;
    let mut last_tick = Instant::now();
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
                        &cfg,
                        state.as_ref(),
                        failure.as_deref(),
                        checking,
                        next_check,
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
                &cfg,
                state.as_ref(),
                failure.as_deref(),
                checking,
                next_check,
            );
        }

        // Keep "Last check" / "Next check" current.
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            handle.update(|_| {});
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
                    &cfg,
                    state.as_ref(),
                    failure.as_deref(),
                    checking,
                    next_check,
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
                    &cfg,
                    state.as_ref(),
                    failure.as_deref(),
                    checking,
                    next_check,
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

/// The wall-clock time of a future `Instant`.
fn wall_clock(at: Instant) -> SystemTime {
    SystemTime::now() + at.saturating_duration_since(Instant::now())
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    handle: &ksni::blocking::Handle<UpdateTray>,
    icons: &mut icon::Cache,
    cfg: &Config,
    st: Option<&State>,
    failure: Option<&str>,
    checking: bool,
    next_check: Instant,
) {
    let view = appearance(st, failure, checking);
    let pixmaps = icons.get(cfg.icon_style, view.badge);
    let (portage, flatpak) = st.map(entries).unwrap_or_default();
    let checked_at = st.and_then(|s| s.checked_at);
    let next = wall_clock(next_check);
    let hide = cfg.tray_hide_when_up_to_date;
    let per_page = cfg.tray_updates_per_page;
    handle.update(move |t| {
        t.view = view;
        t.pixmaps = pixmaps;
        t.checking = checking;
        t.portage = portage;
        t.flatpak = flatpak;
        t.checked_at = checked_at;
        t.next_check = next;
        t.hide_when_up_to_date = hide;
        t.per_page = per_page;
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
    use crate::emerge::{Attention, AttentionKind, PackageChange};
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

    #[test]
    fn menu_entries_and_links() {
        let mut st = one_update();
        st.portage.push(PackageChange {
            kind: ChangeKind::Upgrade,
            package: "dev-python/typing_extensions".into(),
            new_version: "4.15.0".into(),
            old_version: Some("4.14.1".into()),
            slot: None,
            repo: None,
            is_bin: false,
            from_binpkg: false,
        });
        st.flatpak.push(crate::state::FlatpakUpdate {
            application: "org.kde.kdenlive".into(),
            version: "25.12".into(),
            branch: "stable".into(),
            origin: "flathub".into(),
            installation: "user".into(),
        });
        let (portage, flatpak) = entries(&st);
        assert_eq!(portage[0].label, "a/b 1 (rebuild)");
        assert_eq!(
            portage[1].label,
            "dev-python/typing_extensions 4.14.1 → 4.15.0"
        );
        assert_eq!(
            portage[1].link,
            Link::Ebuild {
                cpv: "dev-python/typing_extensions-4.15.0".into(),
                installed: Some("dev-python/typing_extensions-4.14.1".into()),
            }
        );
        assert_eq!(
            label_text(&portage[1].label),
            "dev-python/typing__extensions 4.14.1 → 4.15.0"
        );
        assert_eq!(flatpak[0].link, Link::Flathub("org.kde.kdenlive".into()));
    }

    #[test]
    fn homepage_and_times() {
        assert_eq!(
            first_url("https://wiki.gentoo.org/wiki/Project:Portage\n").as_deref(),
            Some("https://wiki.gentoo.org/wiki/Project:Portage")
        );
        assert_eq!(
            first_url("ftp://x https://a.example/ https://b.example/").as_deref(),
            Some("https://a.example/")
        );
        assert_eq!(first_url(""), None);
        assert_eq!(until(30), "in less than a minute");
        assert_eq!(until(55 * 60), "in 55 min");
        assert_eq!(until(2 * 3600 + 600), "in 2 h 10 min");
    }

    fn tray(st: &State, hide: bool, per_page: usize) -> UpdateTray {
        let (portage, flatpak) = entries(st);
        UpdateTray {
            view: appearance(Some(st), None, false),
            pixmaps: Vec::new(),
            checking: false,
            exe: String::new(),
            tx: mpsc::channel().0,
            portage,
            flatpak,
            checked_at: st.checked_at,
            next_check: SystemTime::now() + Duration::from_secs(600),
            hide_when_up_to_date: hide,
            per_page,
        }
    }

    #[test]
    fn hides_only_when_nothing_to_show() {
        use ksni::Tray;
        let idle = State {
            checked_at: Some(crate::state::now()),
            ..Default::default()
        };
        assert_eq!(tray(&idle, true, 0).status(), ksni::Status::Passive);
        assert_eq!(tray(&idle, false, 0).status(), ksni::Status::Active);
        assert_eq!(tray(&one_update(), true, 0).status(), ksni::Status::Active);
    }

    fn labels(items: &[MenuItem<UpdateTray>]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                MenuItem::Standard(s) => s.label.clone(),
                MenuItem::SubMenu(s) => format!("{} >", s.label),
                MenuItem::Separator => "-".into(),
                _ => "?".into(),
            })
            .collect()
    }

    #[test]
    fn menu_lists_updates_with_pages() {
        use ksni::Tray;
        let mut st = one_update();
        for n in 0..4 {
            let mut p = st.portage[0].clone();
            p.package = format!("c/p{n}");
            st.portage.push(p);
        }
        let menu = tray(&st, false, 2).menu();
        let l = labels(&menu);
        assert_eq!(l[..2], ["5 update(s) available", "Portage (5) >"]);
        assert!(l.contains(&"Last check: just now".to_string()));
        assert!(l.iter().any(|x| x.starts_with("Next check in ")));
        // 5 entries, 2 per page: a, b, Next page > (c, d, Next page > (e)).
        let MenuItem::SubMenu(sub) = &menu[1] else {
            panic!("expected a submenu");
        };
        assert_eq!(
            labels(&sub.submenu),
            ["a/b 1 (rebuild)", "c/p0 1 (rebuild)", "Next page >"]
        );
    }
}
