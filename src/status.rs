//! `status`: a one-screen summary.

use std::fmt::Write;

use crate::runner::{Cmd, CommandRunner};
use crate::state::{State, format_time};
use crate::system::{self, SysPaths};

/// Repository snapshot date from metadata/timestamp.chk
/// ("Tue, 08 Dec 2026 00:45:00 +0000"), falling back to its mtime.
pub fn repo_snapshot(paths: &SysPaths) -> Option<i64> {
    let parsed = std::fs::read_to_string(&paths.sync_timestamp)
        .ok()
        .and_then(|t| chrono::DateTime::parse_from_rfc2822(t.trim()).ok())
        .map(|d| d.timestamp());
    parsed.or_else(|| system::mtime_secs(&paths.sync_timestamp))
}

/// `systemctl show` of the sync timer, as "active, last run ..." or
/// "not installed".
pub fn timer_status(r: &dyn CommandRunner) -> String {
    let cmd = Cmd::new("systemctl").args([
        "show",
        "-p",
        "LoadState",
        "-p",
        "ActiveState",
        "-p",
        "LastTriggerUSec",
        "gentoo-update-sync.timer",
    ]);
    let Ok(out) = r.output(&cmd) else {
        return "unknown (systemctl not available)".into();
    };
    let field = |k: &str| {
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if field("LoadState") == "not-found" {
        return "not installed (see README: gentoo-update-sync.timer)".into();
    }
    let last = field("LastTriggerUSec");
    let last = if last.is_empty() || last == "n/a" {
        "never ran".to_string()
    } else {
        format!("last run {last}")
    };
    format!("{}, {last}", field("ActiveState"))
}

pub fn render(st: Option<&State>, paths: &SysPaths, timer: &str) -> String {
    let mut s = String::new();
    let row = |s: &mut String, k: &str, v: &str| {
        let _ = writeln!(s, "  {k:<20} {v}");
    };
    s.push_str("gentoo-update status\n\n");

    match st.and_then(|st| st.checked_at.map(|t| (st, t))) {
        Some((st, t)) => {
            row(&mut s, "Last check:", &format_time(t));
            let c = st.counts();
            row(
                &mut s,
                "Pending:",
                &format!(
                    "{} Portage ({} upgrades, {} new, {} rebuilds, {} downgrades), {} Flatpak",
                    c.total(),
                    c.upgrades,
                    c.new,
                    c.rebuilds,
                    c.downgrades,
                    st.flatpak.len()
                ),
            );
            if !st.attention.is_empty() {
                row(
                    &mut s,
                    "Needs attention:",
                    &format!(
                        "{} emerge problem(s), see `gentoo-update list`",
                        st.attention.len()
                    ),
                );
            }
            row(&mut s, "Unread news:", &st.news.unread.to_string());
            row(&mut s, "GLSAs:", &st.glsa.len().to_string());
            if !st.errors.is_empty() {
                row(&mut s, "Check problems:", &st.errors.len().to_string());
            }
        }
        None => row(&mut s, "Last check:", "never (run `gentoo-update check`)"),
    }

    row(
        &mut s,
        "Portage tree:",
        &repo_snapshot(paths).map_or("unknown".into(), |t| {
            format!("snapshot from {}", format_time(t))
        }),
    );
    row(&mut s, "Sync timer:", timer);

    let world = match st.and_then(|s| s.last_world_update) {
        Some(t) => format_time(t),
        None => match system::last_merge_time(&paths.vdb) {
            Some(t) => format!("not recorded; last package merged {}", format_time(t)),
            None => "unknown".into(),
        },
    };
    row(&mut s, "Last @world update:", &world);

    let running = system::running_kernel(&paths.osrelease).unwrap_or_else(|| "?".into());
    let reboot = match system::reboot_for_kernel(paths) {
        Some(newer) => format!("yes: kernel {newer} is installed, {running} is running"),
        None => format!("no (running {running})"),
    };
    row(&mut s, "Reboot needed:", &reboot);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::FakeRunner;

    const SHOW: &str =
        "systemctl show -p LoadState -p ActiveState -p LastTriggerUSec gentoo-update-sync.timer";

    #[test]
    fn timer_states() {
        // As captured on the target machine before installing the units.
        let r = FakeRunner::new().respond_text(
            SHOW,
            "LoadState=not-found\nActiveState=inactive\nLastTriggerUSec=\n",
            0,
        );
        assert!(timer_status(&r).starts_with("not installed"));
        let r = FakeRunner::new().respond_text(
            SHOW,
            "LoadState=loaded\nActiveState=active\nLastTriggerUSec=Wed 2026-12-09 04:12:01 +07\n",
            0,
        );
        assert_eq!(
            timer_status(&r),
            "active, last run Wed 2026-12-09 04:12:01 +07"
        );
    }

    #[test]
    fn render_with_fake_system() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let ts = d.path().join("timestamp.chk");
        std::fs::write(&ts, "Tue, 08 Dec 2026 00:45:00 +0000\n")?;
        let os = d.path().join("osrelease");
        std::fs::write(&os, "6.18.67-gentoo-dist-bin\n")?;
        std::fs::create_dir_all(d.path().join("modules/6.18.70-gentoo-dist-bin/kernel"))?;
        let paths = SysPaths {
            sync_timestamp: ts,
            osrelease: os,
            modules: d.path().join("modules"),
            vdb: d.path().join("vdb"),
            ..SysPaths::default()
        };
        assert_eq!(repo_snapshot(&paths), Some(1_796_690_700));
        let st = State {
            checked_at: Some(crate::state::now()),
            ..Default::default()
        };
        let out = render(Some(&st), &paths, "active");
        assert!(out.contains("Reboot needed:       yes: kernel 6.18.70-gentoo-dist-bin"));
        assert!(out.contains("Last @world update:  unknown"));
        assert!(out.contains("Pending:             0 Portage"));
        Ok(())
    }
}
