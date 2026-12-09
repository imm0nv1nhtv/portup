//! User configuration: `$XDG_CONFIG_HOME/portup/config.toml`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub check_interval_minutes: u64,
    pub terminal: String,
    /// Arguments placed between the terminal and the command. `None` means
    /// "pick a sensible default for the terminal" (e.g. `-e` for Konsole).
    pub terminal_args: Option<Vec<String>>,
    /// Look of the Gentoo logo in the tray.
    pub icon_style: crate::icon::Style,
    /// Hide the tray icon (SNI status "Passive") while nothing is pending.
    pub tray_hide_when_up_to_date: bool,
    /// Pending updates per tray submenu page; 0 shows them all on one page.
    pub tray_updates_per_page: usize,
    /// sudo, sudo-rs, doas or run0. `None`: the first one installed.
    pub privilege_command: Option<String>,
    /// How many recent news items `news` and `update` list.
    pub news_count: usize,
    /// Colours in terminal output (the NO_COLOR variable also turns them off).
    pub color: bool,
    /// Only say that old archives can be removed, without listing them.
    pub hide_cache_list: bool,
    pub include_flatpak: bool,
    pub run_glsa: bool,
    pub depclean_always_ask: bool,
    pub extra_emerge_args: Vec<String>,
    pub notify: NotifyConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyConfig {
    pub updates: bool,
    pub news: bool,
    pub security: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            check_interval_minutes: 60,
            terminal: "konsole".into(),
            terminal_args: None,
            icon_style: crate::icon::Style::Color,
            tray_hide_when_up_to_date: false,
            tray_updates_per_page: 0,
            privilege_command: None,
            news_count: 5,
            color: true,
            hide_cache_list: false,
            include_flatpak: true,
            run_glsa: true,
            depclean_always_ask: true,
            extra_emerge_args: Vec::new(),
            notify: NotifyConfig::default(),
        }
    }
}

impl Default for NotifyConfig {
    fn default() -> Self {
        NotifyConfig {
            updates: true,
            news: true,
            security: true,
        }
    }
}

/// Written on first run. Every value equals the built-in default, so the
/// file documents the options without changing behaviour.
pub const DEFAULT_CONFIG: &str = r#"# portup configuration.
# Every setting below shows its default value; delete a line to go back to it.

# How often the tray re-reads the Portage tree and Flatpak remotes, in minutes.
# The check runs as your user and never needs root.
check_interval_minutes = 60

# Terminal used by the tray to run the interactive commands.
# If it cannot be found, $TERMINAL is tried, then xdg-terminal-exec.
terminal = "konsole"

# Arguments put between the terminal and the command. Leave unset to use a
# default suited to the terminal ("-e" for konsole, xterm, alacritty...).
# terminal_args = ["-e"]

# Tray icon: the Gentoo logo with a status badge.
#   "color" - the official purple and white logo
#   "light" - flat white logo, for dark panels
#   "dark"  - flat dark logo, for light panels
icon_style = "color"

# Hide the tray icon while there is nothing to do, and show it again when
# updates, news or advisories arrive. In Plasma this needs the entry's
# visibility set to "Shown when relevant" (System Tray Settings > Entries).
tray_hide_when_up_to_date = false

# Pending updates listed per page in the tray menu (0 = all on one page).
tray_updates_per_page = 0

# Program used for the steps that need root: "sudo", "sudo-rs", "doas" or
# "run0". Leave unset to use the first of these that is installed.
# privilege_command = "doas"

# Number of recent Gentoo news items listed by `portup news` and before an
# update. Unread items are always listed.
news_count = 5

# Coloured terminal output. Setting the NO_COLOR environment variable also
# turns colours off.
color = true

# During cleanup, only say how much space old source archives and binary
# packages take instead of listing every file.
hide_cache_list = false

# Also look for (and apply) Flatpak updates, system and user installations.
include_flatpak = true

# Run glsa-check (app-portage/gentoolkit) to list security advisories that
# affect this system.
run_glsa = true

# Make `emerge --depclean` ask again before removing anything, after the
# list of packages has been shown and you said yes.
depclean_always_ask = true

# Extra arguments appended to the emerge @world command, both for the check
# and the real update. EMERGE_DEFAULT_OPTS from make.conf always applies.
# Example: extra_emerge_args = ["--backtrack=50"]
extra_emerge_args = []

[notify]
# Desktop notification when updates become available.
updates = true
# Desktop notification when unread Gentoo news arrives.
news = true
# Desktop notification when a GLSA affects an installed package.
security = true
"#;

impl Config {
    pub fn parse(text: &str, path: &Path) -> Result<Config> {
        toml::from_str(text).map_err(|e| Error::Parse {
            path: path.to_path_buf(),
            message: e.to_string(),
        })
    }

    /// Load the config, writing the commented default file if none exists.
    pub fn load_or_create(path: &Path) -> Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
                }
                std::fs::write(path, DEFAULT_CONFIG).map_err(|e| Error::io(path, e))?;
                Ok(Config::default())
            }
            Err(e) => Err(Error::io(path, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_matches_builtin_defaults() {
        let parsed = Config::parse(DEFAULT_CONFIG, Path::new("default")).ok();
        assert_eq!(parsed, Some(Config::default()));
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let c = Config::parse(
            "terminal = \"foot\"\nicon_style = \"dark\"\n[notify]\nnews = false\n",
            Path::new("x"),
        );
        let c = c.ok();
        assert_eq!(c.as_ref().map(|c| c.terminal.as_str()), Some("foot"));
        assert_eq!(c.as_ref().map(|c| c.notify.news), Some(false));
        assert_eq!(
            c.as_ref().map(|c| c.icon_style),
            Some(crate::icon::Style::Dark)
        );
        assert_eq!(c.as_ref().map(|c| c.notify.updates), Some(true));
        assert_eq!(c.as_ref().map(|c| c.news_count), Some(5));
        assert_eq!(c.map(|c| c.check_interval_minutes), Some(60));
    }

    #[test]
    fn privilege_command_is_optional() {
        let c = Config::parse("privilege_command = \"doas\"\n", Path::new("x")).ok();
        assert_eq!(c.and_then(|c| c.privilege_command).as_deref(), Some("doas"));
    }

    #[test]
    fn unknown_key_is_rejected_with_path() {
        let err = Config::parse("chek_interval = 5", Path::new("/c.toml")).err();
        let msg = err.map(|e| e.to_string()).unwrap_or_default();
        assert!(msg.starts_with("could not parse /c.toml"), "{msg}");
    }

    #[test]
    fn first_run_creates_file() -> Result<()> {
        let dir = tempfile::tempdir().map_err(|e| Error::Other(e.to_string()))?;
        let path = dir.path().join("sub/config.toml");
        let c = Config::load_or_create(&path)?;
        assert_eq!(c, Config::default());
        let written = std::fs::read_to_string(&path).map_err(|e| Error::io(&path, e))?;
        assert_eq!(written, DEFAULT_CONFIG);
        Ok(())
    }
}
