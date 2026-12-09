//! `check`: find out what an update would do, without changing anything.
//!
//! Every probe is independent: when one fails (no network for Flatpak,
//! gentoolkit missing...) its error is recorded in the state and the others
//! still run, so the tray can show partial results plus a warning.

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::emerge::{self, Plan};
use crate::error::{Error, Result};
use crate::runner::{Cmd, CommandRunner};
use crate::state::{Advisory, FlatpakUpdate, News, STATE_VERSION, State};

/// The read-only @world query. Shared with `update --dry-run`.
pub fn world_pretend_cmd(cfg: &Config) -> Cmd {
    Cmd::new("emerge")
        .args(["-puDN", "--with-bdeps=y", "--color=n", "@world"])
        .args(cfg.extra_emerge_args.iter().cloned())
        // Stable, untranslated output for the parser.
        .env("LC_ALL", "C")
        .env("NOCOLOR", "true")
}

pub fn portage(r: &dyn CommandRunner, cfg: &Config) -> Result<Plan> {
    let cmd = world_pretend_cmd(cfg);
    let out = r.output(&cmd)?;
    // emerge prints the package list on stdout and most problems on stderr.
    let text = format!("{}\n{}", out.stdout, out.stderr);
    Ok(emerge::parse_pretend(&text, out.code))
}

pub fn flatpak(r: &dyn CommandRunner) -> Result<Vec<FlatpakUpdate>> {
    let mut all = Vec::new();
    for inst in ["system", "user"] {
        let cmd = Cmd::new("flatpak").args([
            "remote-ls",
            "--updates",
            &format!("--{inst}"),
            "--columns=application,version,branch,origin",
        ]);
        let out = r.output(&cmd)?.check(&cmd)?;
        all.extend(parse_flatpak(&out.stdout, inst));
    }
    Ok(all)
}

pub fn parse_flatpak(text: &str, installation: &str) -> Vec<FlatpakUpdate> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| {
            let mut cols = l.split('\t').map(str::trim);
            let application = cols.next()?.to_string();
            // A header is printed when stdout is a terminal; skip it anyway.
            if application == "Application ID" || application.is_empty() {
                return None;
            }
            Some(FlatpakUpdate {
                application,
                version: cols.next().unwrap_or("").to_string(),
                branch: cols.next().unwrap_or("").to_string(),
                origin: cols.next().unwrap_or("").to_string(),
                installation: installation.to_string(),
            })
        })
        .collect()
}

pub fn news(r: &dyn CommandRunner) -> Result<News> {
    let cmd = Cmd::new("eselect").args(["news", "count", "new"]);
    let out = r.output(&cmd)?.check(&cmd)?;
    let unread: u32 = out.stdout.trim().parse().map_err(|_| {
        Error::Other(format!(
            "`{}` printed {:?}, expected a number",
            cmd.display(),
            out.stdout.trim()
        ))
    })?;
    let mut titles = Vec::new();
    if unread > 0 {
        // `eselect news list` exits non-zero on some versions even when it
        // lists the items, so its exit code is ignored.
        let list = Cmd::new("eselect").args(["news", "list"]);
        titles = parse_unread_titles(&r.output(&list)?.stdout);
    }
    Ok(News { unread, titles })
}

/// Unread entries are marked with an `N` after the index:
/// `  [30]  N  2026-11-20  Title`.
pub fn parse_unread_titles(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let rest = l.trim_start().strip_prefix('[')?;
            let (_, rest) = rest.split_once(']')?;
            let rest = rest.trim_start().strip_prefix("N ")?;
            let rest = rest.trim_start();
            // Skip the date column.
            let (_, title) = rest.split_once(char::is_whitespace)?;
            Some(title.trim().to_string())
        })
        .collect()
}

pub fn glsa(r: &dyn CommandRunner) -> Result<Vec<Advisory>> {
    let cmd = Cmd::new("glsa-check").args(["-t", "all"]);
    let out = r.output(&cmd)?.check(&cmd)?;
    let ids: Vec<String> = out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| is_glsa_id(l))
        .map(str::to_string)
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    // `-t` only prints IDs; `-l` gives the title and affected packages.
    let list = Cmd::new("glsa-check")
        .args(["-n", "-l"])
        .args(ids.iter().cloned());
    let listed = parse_glsa_list(&r.output(&list)?.check(&list)?.stdout);
    Ok(ids
        .into_iter()
        .map(|id| {
            listed
                .iter()
                .find(|a| a.id == id)
                .cloned()
                .unwrap_or(Advisory {
                    id,
                    title: String::new(),
                    packages: Vec::new(),
                })
        })
        .collect())
}

fn is_glsa_id(s: &str) -> bool {
    match s.split_once('-') {
        Some((a, b)) => {
            a.len() == 6
                && a.bytes().all(|c| c.is_ascii_digit())
                && !b.is_empty()
                && b.bytes().all(|c| c.is_ascii_digit())
        }
        None => false,
    }
}

/// `202611-13 [N] PHP: Multiple Vulnerabilities ( dev-lang/php )`
pub fn parse_glsa_list(text: &str) -> Vec<Advisory> {
    text.lines()
        .filter_map(|l| {
            let (id, rest) = l.trim().split_once(' ')?;
            if !is_glsa_id(id) {
                return None;
            }
            let rest = rest.trim_start();
            let rest = match rest.strip_prefix('[') {
                Some(r) => r.split_once(']')?.1.trim_start(),
                None => rest,
            };
            let (title, packages) = match rest.rfind(" ( ") {
                Some(i) => (
                    &rest[..i],
                    rest[i + 3..]
                        .trim_end_matches(')')
                        .split_whitespace()
                        .map(str::to_string)
                        .collect(),
                ),
                None => (rest, Vec::new()),
            };
            Some(Advisory {
                id: id.to_string(),
                title: title.trim().to_string(),
                packages,
            })
        })
        .collect()
}

/// CONFIG_PROTECT and CONFIG_PROTECT_MASK, as Portage sees them.
pub fn config_protect(r: &dyn CommandRunner) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let cmd = Cmd::new("portageq").args(["envvar", "CONFIG_PROTECT", "CONFIG_PROTECT_MASK"]);
    let out = r.output(&cmd)?.check(&cmd)?;
    let mut lines = out.stdout.lines();
    let split = |l: Option<&str>| -> Vec<PathBuf> {
        l.unwrap_or("")
            .split_whitespace()
            .map(PathBuf::from)
            .collect()
    };
    let protect = split(lines.next());
    let mask = split(lines.next());
    Ok((protect, mask))
}

/// Pending `._cfgNNNN_name` files under the protected directories.
/// Returns the files found and how many directories could not be read
/// (some of /etc is root-only; `update` re-checks those with sudo).
pub fn find_cfg_files(protect: &[PathBuf], mask: &[PathBuf]) -> (Vec<String>, usize) {
    let mut found = Vec::new();
    let mut unreadable = 0;
    let mut stack: Vec<PathBuf> = protect.to_vec();
    while let Some(path) = stack.pop() {
        if mask.iter().any(|m| path.starts_with(m)) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(entries) => stack.extend(entries.flatten().map(|e| e.path())),
                Err(_) => unreadable += 1,
            }
        } else if is_cfg_file(&path) {
            found.push(path.display().to_string());
        }
    }
    found.sort();
    (found, unreadable)
}

fn is_cfg_file(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("._cfg"))
        .is_some_and(|rest| {
            rest.len() > 5 && rest[..4].bytes().all(|b| b.is_ascii_digit()) && &rest[4..5] == "_"
        })
}

/// Run every probe and build a new state. `previous` keeps fields that
/// `check` does not own (the last @world update time).
pub fn run(r: &dyn CommandRunner, cfg: &Config, previous: Option<&State>) -> State {
    let mut st = State {
        version: STATE_VERSION,
        last_world_update: previous.and_then(|p| p.last_world_update),
        ..Default::default()
    };

    match portage(r, cfg) {
        Ok(plan) => {
            st.portage = plan.packages;
            st.attention = plan.attention;
        }
        Err(e) => st.errors.push(format!("Portage: {e}")),
    }
    if cfg.include_flatpak {
        match flatpak(r) {
            Ok(f) => st.flatpak = f,
            // Flatpak is optional (USE=-flatpak): absent means nothing to do.
            Err(Error::Spawn { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => st.errors.push(format!("Flatpak: {e}")),
        }
    }
    match news(r) {
        Ok(n) => st.news = n,
        Err(e) => st.errors.push(format!("News: {e}")),
    }
    if cfg.run_glsa {
        match glsa(r) {
            Ok(g) => st.glsa = g,
            Err(e) => st.errors.push(format!("GLSA: {e}")),
        }
    }
    match config_protect(r) {
        Ok((protect, mask)) => st.config_updates = find_cfg_files(&protect, &mask).0,
        Err(e) => st.errors.push(format!("Config files: {e}")),
    }
    st.checked_at = Some(crate::state::now());
    st
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emerge::{AttentionKind, ChangeKind};
    use crate::runner::fake::{FakeRunner, fixture};

    const WORLD: &str = "emerge -puDN --with-bdeps=y --color=n @world";
    const FP_SYS: &str =
        "flatpak remote-ls --updates --system --columns=application,version,branch,origin";
    const FP_USER: &str =
        "flatpak remote-ls --updates --user --columns=application,version,branch,origin";
    const PORTAGEQ: &str = "portageq envvar CONFIG_PROTECT CONFIG_PROTECT_MASK";

    /// The machine as captured: everything up to date.
    fn real_up_to_date() -> FakeRunner {
        FakeRunner::new()
            .respond(WORLD, Some("real-emerge-world-uptodate.txt"), None, 0)
            .respond(
                FP_SYS,
                Some("real-flatpak-remote-ls-system-none.txt"),
                None,
                0,
            )
            .respond(
                FP_USER,
                Some("real-flatpak-remote-ls-system-none.txt"),
                None,
                0,
            )
            .respond(
                "eselect news count new",
                Some("real-eselect-news-count-0.txt"),
                None,
                0,
            )
            .respond(
                "glsa-check -t all",
                Some("real-glsa-check-none.stdout.txt"),
                Some("real-glsa-check-none.stderr.txt"),
                0,
            )
            .respond_text(PORTAGEQ, "/nonexistent-protect\n\n", 0)
    }

    #[test]
    fn up_to_date_system() {
        let r = real_up_to_date();
        let st = run(&r, &Config::default(), None);
        assert!(st.errors.is_empty(), "{:?}", st.errors);
        assert_eq!(st.pending_total(), 0);
        assert_eq!(st.news.unread, 0);
        assert!(st.glsa.is_empty());
        assert!(st.checked_at.is_some());
        // News titles are only listed when something is unread.
        assert!(!r.calls.borrow().iter().any(|c| c == "eselect news list"));
    }

    #[test]
    fn everything_pending() {
        let r = FakeRunner::new()
            .respond(WORLD, Some("synthetic-emerge-upgrades.txt"), None, 0)
            .respond(
                FP_SYS,
                Some("synthetic-flatpak-remote-ls-system.txt"),
                None,
                0,
            )
            .respond(
                FP_USER,
                Some("synthetic-flatpak-remote-ls-user.txt"),
                None,
                0,
            )
            .respond(
                "eselect news count new",
                Some("synthetic-eselect-news-count-3.txt"),
                None,
                0,
            )
            .respond(
                "eselect news list",
                Some("synthetic-eselect-news-list-unread.txt"),
                None,
                0,
            )
            .respond(
                "glsa-check -t all",
                Some("synthetic-glsa-check-affected.stdout.txt"),
                Some("synthetic-glsa-check-affected.stderr.txt"),
                0,
            )
            .respond(
                "glsa-check -n -l 202611-13 202612-02",
                Some("synthetic-glsa-check-list.txt"),
                None,
                0,
            )
            .respond_text(PORTAGEQ, "/nonexistent\n\n", 0);
        let st = run(&r, &Config::default(), None);
        assert!(st.errors.is_empty(), "{:?}", st.errors);
        let c = st.counts();
        assert_eq!((c.upgrades, c.new, c.rebuilds, c.downgrades), (6, 1, 1, 1));
        assert_eq!(st.flatpak.len(), 4);
        assert_eq!(st.flatpak[3].installation, "user");
        assert_eq!(st.news.unread, 3);
        assert_eq!(st.news.titles[2], "KDE Plasma 6.6 upgrade notes");
        assert_eq!(st.glsa.len(), 2);
        assert_eq!(
            st.glsa[1].packages,
            vec!["www-client/firefox", "www-client/firefox-bin"]
        );
        assert_eq!(
            st.glsa[1].title,
            "Mozilla Firefox: Multiple Vulnerabilities"
        );
    }

    #[test]
    fn emerge_problems_are_attention_not_errors() {
        let r = real_up_to_date().respond(WORLD, Some("synthetic-emerge-blocker.txt"), None, 1);
        let st = run(&r, &Config::default(), None);
        assert!(st.errors.is_empty());
        assert_eq!(st.attention[0].kind, AttentionKind::Blocker);
        assert_eq!(st.portage[0].kind, ChangeKind::Upgrade);
    }

    #[test]
    fn failing_probe_is_recorded_and_others_still_run() {
        // No response for glsa-check: the fake reports "could not start".
        let r = FakeRunner::new()
            .respond(WORLD, Some("real-emerge-rebuild-new.txt"), None, 0)
            .respond_text(FP_SYS, "", 0)
            .respond_text(FP_USER, "", 1)
            .respond(
                "eselect news count new",
                Some("real-eselect-news-count-0.txt"),
                None,
                0,
            )
            .respond_text(PORTAGEQ, "\n\n", 0);
        let st = run(&r, &Config::default(), None);
        assert_eq!(st.portage.len(), 4);
        assert_eq!(st.errors.len(), 2, "{:?}", st.errors);
        assert!(st.errors[0].contains("--user") && st.errors[0].contains("exit code 1"));
        assert!(st.errors[1].starts_with("GLSA: could not start `glsa-check -t all`"));
    }

    #[test]
    fn disabled_probes_are_skipped_and_previous_update_time_kept() {
        let cfg = Config {
            include_flatpak: false,
            run_glsa: false,
            extra_emerge_args: vec!["--backtrack=50".into()],
            ..Config::default()
        };
        let r = FakeRunner::new()
            .respond(
                &format!("{WORLD} --backtrack=50"),
                Some("real-emerge-world-uptodate.txt"),
                None,
                0,
            )
            .respond(
                "eselect news count new",
                Some("real-eselect-news-count-0.txt"),
                None,
                0,
            )
            .respond_text(PORTAGEQ, "\n\n", 0);
        let prev = State {
            last_world_update: Some(42),
            ..Default::default()
        };
        let st = run(&r, &cfg, Some(&prev));
        assert!(st.errors.is_empty(), "{:?}", st.errors);
        assert_eq!(st.last_world_update, Some(42));
        assert!(!r.calls.borrow().iter().any(|c| c.starts_with("flatpak")));
    }

    #[test]
    fn missing_flatpak_is_not_an_error() {
        // FakeRunner answers unknown commands with "not found", like a
        // system without sys-apps/flatpak.
        let r = FakeRunner::new()
            .respond(WORLD, Some("real-emerge-world-uptodate.txt"), None, 0)
            .respond(
                "eselect news count new",
                Some("real-eselect-news-count-0.txt"),
                None,
                0,
            )
            .respond_text("glsa-check -t all", "", 0)
            .respond_text(PORTAGEQ, "\n\n", 0);
        let st = run(&r, &Config::default(), None);
        assert!(st.errors.is_empty(), "{:?}", st.errors);
    }

    #[test]
    fn real_news_list_has_no_unread() {
        assert!(parse_unread_titles(&fixture("real-eselect-news-list-all-read.txt")).is_empty());
    }

    #[test]
    fn cfg_files_found_and_masked() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let etc = dir.path().join("etc");
        std::fs::create_dir_all(etc.join("portage"))?;
        std::fs::create_dir_all(etc.join("env.d"))?;
        std::fs::write(etc.join("portage/._cfg0000_make.conf"), "")?;
        std::fs::write(etc.join("env.d/._cfg0001_99foo"), "")?;
        std::fs::write(etc.join("._cfgxxxx_nope"), "")?;
        let (found, unreadable) = find_cfg_files(std::slice::from_ref(&etc), &[etc.join("env.d")]);
        assert_eq!(unreadable, 0);
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("portage/._cfg0000_make.conf"));
        Ok(())
    }
}
