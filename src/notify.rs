//! Deciding when the tray shows a desktop notification.
//!
//! Behaviour, in short:
//! - updates: notify when the count goes from zero to non-zero, and never
//!   twice for the same set of pending packages;
//! - news: notify when the number of unread items grows;
//! - security: notify for each GLSA ID not seen before.
//!
//! What was already announced is kept in `notified.json`, so restarting the
//! tray (or logging in again) does not repeat old notifications.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::NotifyConfig;
use crate::error::{Error, Result};
use crate::state::State;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notified {
    /// Fingerprint of the last non-empty set of updates seen.
    pub updates_fingerprint: Option<String>,
    /// Pending count seen in the previous state.
    pub last_pending: usize,
    pub news_unread: u32,
    pub glsa_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub summary: String,
    pub body: String,
    pub icon: &'static str,
}

/// Stable identity of the pending set: sorted "package-version" entries,
/// hashed with FNV-1a (std's hasher is not stable between Rust releases).
pub fn fingerprint(st: &State) -> String {
    let mut items: Vec<String> = st
        .portage
        .iter()
        .map(|p| format!("{}-{}", p.package, p.new_version))
        .chain(
            st.flatpak
                .iter()
                .map(|f| format!("flatpak:{}/{}/{}", f.installation, f.application, f.version)),
        )
        .collect();
    items.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in items.join("\n").bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Compare the new state with what was already announced. Returns the
/// notifications to show and the updated record (to be saved).
pub fn decide(prev: &Notified, st: &State, cfg: &NotifyConfig) -> (Vec<Notice>, Notified) {
    let mut out = Vec::new();
    let mut next = prev.clone();

    // A check that failed for Portage would look like "0 updates"; don't let
    // it reset the counter, or the same updates would be announced again.
    let portage_failed = st.errors.iter().any(|e| e.starts_with("Portage:"));

    let total = st.pending_total();
    if !portage_failed {
        if total > 0 {
            let fp = fingerprint(st);
            if prev.last_pending == 0
                && prev.updates_fingerprint.as_deref() != Some(fp.as_str())
                && cfg.updates
            {
                out.push(updates_notice(st));
            }
            // Remember every non-empty set seen, notified or not, so a set
            // that disappears and comes back (e.g. a flaky check) is quiet.
            next.updates_fingerprint = Some(fp);
        }
        next.last_pending = total;
    }

    if st.news.unread > prev.news_unread && cfg.news {
        let body = match st.news.titles.as_slice() {
            [] => "Read it before updating.".to_string(),
            titles => titles.join("\n"),
        };
        out.push(Notice {
            summary: format!("{} unread Gentoo news item(s)", st.news.unread),
            body,
            icon: "view-pim-news",
        });
    }
    next.news_unread = st.news.unread;

    let fresh: Vec<_> = st
        .glsa
        .iter()
        .filter(|g| !prev.glsa_ids.contains(&g.id))
        .collect();
    if !fresh.is_empty() && cfg.security {
        out.push(Notice {
            summary: format!("{} security advisory(ies) affect this system", fresh.len()),
            body: fresh
                .iter()
                .map(|g| format!("GLSA {}: {}", g.id, g.title))
                .collect::<Vec<_>>()
                .join("\n"),
            icon: "security-low",
        });
    }
    // Forget fixed advisories so they are announced again if they come back.
    next.glsa_ids = st.glsa.iter().map(|g| g.id.clone()).collect();

    (out, next)
}

fn updates_notice(st: &State) -> Notice {
    let c = st.counts();
    let mut parts = Vec::new();
    if c.upgrades > 0 {
        parts.push(format!("{} upgrade(s)", c.upgrades));
    }
    if c.new > 0 {
        parts.push(format!("{} new", c.new));
    }
    if c.rebuilds > 0 {
        parts.push(format!("{} rebuild(s)", c.rebuilds));
    }
    if c.downgrades > 0 {
        parts.push(format!("{} downgrade(s)", c.downgrades));
    }
    if !st.flatpak.is_empty() {
        parts.push(format!("{} Flatpak", st.flatpak.len()));
    }
    Notice {
        summary: format!("{} update(s) available", st.pending_total()),
        body: parts.join(", "),
        icon: "update-low",
    }
}

impl Notified {
    pub fn load(path: &Path) -> Notified {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| Error::Other(e.to_string()))?;
        std::fs::write(path, text).map_err(|e| Error::io(path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emerge::{ChangeKind, PackageChange};
    use crate::state::{Advisory, News};

    fn pkg(name: &str, v: &str) -> PackageChange {
        PackageChange {
            kind: ChangeKind::Upgrade,
            package: name.into(),
            new_version: v.into(),
            old_version: None,
            slot: None,
            repo: None,
            is_bin: false,
            from_binpkg: false,
        }
    }

    fn with(pkgs: Vec<PackageChange>) -> State {
        State {
            portage: pkgs,
            ..Default::default()
        }
    }

    const ALL: NotifyConfig = NotifyConfig {
        updates: true,
        news: true,
        security: true,
    };

    #[test]
    fn zero_to_some_notifies_once() {
        let st = with(vec![pkg("a/b", "2")]);
        let (n, rec) = decide(&Notified::default(), &st, &ALL);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].summary, "1 update(s) available");
        // Same state again: nothing.
        let (n, rec) = decide(&rec, &st, &ALL);
        assert!(n.is_empty());
        // Growing from 1 to 2 is not "0 -> >0": nothing.
        let (n, rec) = decide(&rec, &with(vec![pkg("a/b", "2"), pkg("c/d", "1")]), &ALL);
        assert!(n.is_empty());
        // Back to 0, then the very same set reappears: still nothing.
        let (_, rec) = decide(&rec, &with(vec![]), &ALL);
        let (n, rec) = decide(&rec, &with(vec![pkg("a/b", "2"), pkg("c/d", "1")]), &ALL);
        assert!(n.is_empty());
        // After an update, a different set: notify.
        let (_, rec) = decide(&rec, &with(vec![]), &ALL);
        let (n, _) = decide(&rec, &with(vec![pkg("a/b", "3")]), &ALL);
        assert_eq!(n.len(), 1);
    }

    #[test]
    fn failed_portage_check_does_not_rearm() {
        let st = with(vec![pkg("a/b", "2")]);
        let (_, rec) = decide(&Notified::default(), &st, &ALL);
        let failed = State {
            errors: vec!["Portage: boom".into()],
            ..Default::default()
        };
        let (_, rec) = decide(&rec, &failed, &ALL);
        assert_eq!(rec.last_pending, 1);
    }

    #[test]
    fn news_and_glsa() {
        let st = State {
            news: News {
                unread: 1,
                titles: vec!["Hello".into()],
            },
            glsa: vec![Advisory {
                id: "202612-01".into(),
                title: "X".into(),
                packages: vec![],
            }],
            ..Default::default()
        };
        let (n, rec) = decide(&Notified::default(), &st, &ALL);
        assert_eq!(n.len(), 2);
        assert_eq!(n[1].body, "GLSA 202612-01: X");
        let (n, _) = decide(&rec, &st, &ALL);
        assert!(n.is_empty());
    }

    #[test]
    fn switches_silence_but_still_record() {
        let off = NotifyConfig {
            updates: false,
            news: false,
            security: false,
        };
        let st = with(vec![pkg("a/b", "2")]);
        let (n, rec) = decide(&Notified::default(), &st, &off);
        assert!(n.is_empty());
        let (n, _) = decide(&rec, &st, &ALL);
        assert!(n.is_empty(), "already seen while muted");
    }
}
