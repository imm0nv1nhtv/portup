//! The state file `$XDG_STATE_HOME/gentoo-update/state.json`.
//!
//! The CLI writes it, the tray only reads it. Writes go to a temporary file
//! that is then renamed, so a reader never sees half a file.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::emerge::{Attention, ChangeKind, PackageChange};
use crate::error::{Error, Result};

pub const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub version: u32,
    /// Unix time of the last completed `check`.
    pub checked_at: Option<i64>,
    pub portage: Vec<PackageChange>,
    /// Problems emerge reported that need a human (blockers, masks...).
    pub attention: Vec<Attention>,
    pub flatpak: Vec<FlatpakUpdate>,
    pub news: News,
    pub glsa: Vec<Advisory>,
    /// `._cfg*` files found in the CONFIG_PROTECT directories we can read.
    pub config_updates: Vec<String>,
    /// Parts of the check that failed, each naming the command.
    pub errors: Vec<String>,
    /// Unix time the last `update` finished its @world step successfully.
    pub last_world_update: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FlatpakUpdate {
    pub application: String,
    pub version: String,
    pub branch: String,
    pub origin: String,
    /// "system" or "user".
    pub installation: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct News {
    pub unread: u32,
    pub titles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Advisory {
    pub id: String,
    pub title: String,
    pub packages: Vec<String>,
}

/// Pending Portage work, counted by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub upgrades: usize,
    pub new: usize,
    pub rebuilds: usize,
    pub downgrades: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.upgrades + self.new + self.rebuilds + self.downgrades
    }
}

impl State {
    pub fn counts(&self) -> Counts {
        let mut c = Counts::default();
        for p in &self.portage {
            match p.kind {
                ChangeKind::Upgrade => c.upgrades += 1,
                ChangeKind::New => c.new += 1,
                ChangeKind::Rebuild => c.rebuilds += 1,
                ChangeKind::Downgrade => c.downgrades += 1,
            }
        }
        c
    }

    /// Number of things an update would install, Portage plus Flatpak.
    pub fn pending_total(&self) -> usize {
        self.portage.len() + self.flatpak.len()
    }

    pub fn load(path: &Path) -> Result<Option<State>> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| Error::Parse {
                    path: path.to_path_buf(),
                    message: e.to_string(),
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| Error::Other(format!("{} has no parent", path.display())))?;
        std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
        let text = serde_json::to_string_pretty(self).map_err(|e| Error::Parse {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text + "\n").map_err(|e| Error::io(&tmp, e))?;
        std::fs::rename(&tmp, path).map_err(|e| Error::io(path, e))
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// "2026-12-09 11:30 (5 min ago)" in local time.
pub fn format_time(ts: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_opt(ts, 0).single() else {
        return "unknown".into();
    };
    format!("{} ({})", t.format("%Y-%m-%d %H:%M"), ago(now() - ts))
}

pub fn ago(secs: i64) -> String {
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86400 => "1 day ago".into(),
        s => format!("{} days ago", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_missing_file() -> Result<()> {
        let dir = tempfile::tempdir().map_err(|e| Error::Other(e.to_string()))?;
        let path = dir.path().join("a/state.json");
        assert_eq!(State::load(&path)?, None);
        let s = State {
            version: STATE_VERSION,
            checked_at: Some(1_700_000_000),
            news: News {
                unread: 2,
                titles: vec!["x".into()],
            },
            ..Default::default()
        };
        s.save(&path)?;
        assert_eq!(State::load(&path)?, Some(s));
        Ok(())
    }

    #[test]
    fn corrupt_file_is_a_parse_error() -> Result<()> {
        let dir = tempfile::tempdir().map_err(|e| Error::Other(e.to_string()))?;
        let path = dir.path().join("state.json");
        std::fs::write(&path, "{nope").map_err(|e| Error::io(&path, e))?;
        assert!(matches!(State::load(&path), Err(Error::Parse { .. })));
        Ok(())
    }

    #[test]
    fn ago_buckets() {
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(600), "10 min ago");
        assert_eq!(ago(7200), "2 h ago");
        assert_eq!(ago(86400 + 5), "1 day ago");
        assert_eq!(ago(3 * 86400), "3 days ago");
    }
}
