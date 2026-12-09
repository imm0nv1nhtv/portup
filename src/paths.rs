//! XDG locations used by the program.

use std::env;
use std::path::PathBuf;

pub const APP: &str = "portup";

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    match env::var_os(var) {
        Some(v) if !v.is_empty() && PathBuf::from(&v).is_absolute() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

fn home() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join(APP)
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn state_dir() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state").join(APP)
}

pub fn state_file() -> PathBuf {
    state_dir().join("state.json")
}

/// Bookkeeping of the tray's notifications, kept apart from `state.json` so
/// the CLI and the tray never write the same file.
pub fn notified_file() -> PathBuf {
    state_dir().join("notified.json")
}

/// `$XDG_RUNTIME_DIR` (cleared at logout), for locks; the state directory
/// when it is not set.
pub fn runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(state_dir)
}
