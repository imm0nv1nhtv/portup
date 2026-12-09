//! Human-readable text built from a [`State`].

use std::fmt::Write;

use crate::emerge::ChangeKind;
use crate::state::{State, format_time};
use crate::ui;

/// Full list of pending work, used by `check` and `list`.
pub fn pending(st: &State) -> String {
    let mut s = String::new();
    let c = st.counts();
    match st.checked_at {
        Some(t) => {
            let _ = writeln!(s, "Last check: {}", format_time(t));
        }
        None => s.push_str("No check has run yet: run `portup check`.\n"),
    }

    if !st.errors.is_empty() {
        s.push_str("\nSome checks failed:\n");
        for e in &st.errors {
            let _ = writeln!(s, "  ! {}", e.replace('\n', "\n    "));
        }
    }

    let _ = writeln!(
        s,
        "\nPortage: {} upgrade(s), {} new, {} rebuild(s), {} downgrade(s)",
        c.upgrades, c.new, c.rebuilds, c.downgrades
    );
    for line in portage_lines(st) {
        let _ = writeln!(s, "{line}");
    }

    if !st.attention.is_empty() {
        s.push_str("\nNeeds attention (emerge cannot proceed on its own):\n");
        for a in &st.attention {
            let _ = writeln!(s, "  * {}: {}", a.kind.label(), a.detail);
        }
    }

    if !st.flatpak.is_empty() {
        let _ = writeln!(s, "\nFlatpak: {} update(s)", st.flatpak.len());
        for line in flatpak_lines(st) {
            let _ = writeln!(s, "{line}");
        }
    }

    if st.news.unread > 0 {
        let _ = writeln!(
            s,
            "\nUnread news: {} (read with `portup news`)",
            st.news.unread
        );
        for t in &st.news.titles {
            let _ = writeln!(s, "  - {t}");
        }
    }

    if !st.glsa.is_empty() {
        let _ = writeln!(
            s,
            "\nSecurity advisories affecting this system: {}",
            st.glsa.len()
        );
        for g in &st.glsa {
            let _ = writeln!(s, "  GLSA {} {} [{}]", g.id, g.title, g.packages.join(" "));
        }
    }

    if !st.config_updates.is_empty() {
        let _ = writeln!(
            s,
            "\nConfiguration files waiting for dispatch-conf: {}",
            st.config_updates.len()
        );
        for f in &st.config_updates {
            let _ = writeln!(s, "  {f}");
        }
    }

    if st.pending_total() == 0 && st.attention.is_empty() && st.errors.is_empty() {
        s.push_str("\nThe system is up to date.\n");
    }
    s
}

/// One line per pending Portage change, grouped by kind, with the changed
/// part of the version highlighted.
pub fn portage_lines(st: &State) -> Vec<String> {
    let mut out = Vec::new();
    for kind in [
        ChangeKind::Upgrade,
        ChangeKind::New,
        ChangeKind::Rebuild,
        ChangeKind::Downgrade,
    ] {
        for p in st.portage.iter().filter(|p| p.kind == kind) {
            let tag = match kind {
                ChangeKind::Upgrade => "U",
                ChangeKind::New => "N",
                ChangeKind::Rebuild => "R",
                ChangeKind::Downgrade => "D",
            };
            let mut line = format!("  [{tag}] {}", p.package);
            if let Some(slot) = &p.slot {
                let _ = write!(line, ":{slot}");
            }
            match &p.old_version {
                Some(old) if old != &p.new_version => {
                    let _ = write!(line, "  {}", ui::version_change(old, &p.new_version));
                }
                _ => {
                    let _ = write!(line, "  {}", p.new_version);
                }
            }
            if p.is_bin || p.from_binpkg {
                line.push_str("  (binary)");
            }
            out.push(line);
        }
    }
    out
}

pub fn flatpak_lines(st: &State) -> Vec<String> {
    st.flatpak
        .iter()
        .map(|f| {
            format!(
                "  {} {} ({}, {})",
                f.application, f.version, f.branch, f.installation
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emerge::PackageChange;

    #[test]
    fn up_to_date_message() {
        let st = State {
            checked_at: Some(crate::state::now()),
            ..Default::default()
        };
        assert!(pending(&st).ends_with("The system is up to date.\n"));
    }

    #[test]
    fn package_line() {
        let st = State {
            portage: vec![PackageChange {
                kind: ChangeKind::Upgrade,
                package: "www-client/firefox-bin".into(),
                new_version: "146.0".into(),
                old_version: Some("145.0".into()),
                slot: Some("rapid".into()),
                repo: None,
                is_bin: true,
                from_binpkg: false,
            }],
            ..Default::default()
        };
        assert!(
            pending(&st).contains("  [U] www-client/firefox-bin:rapid  145.0 -> 146.0  (binary)\n")
        );
    }
}
