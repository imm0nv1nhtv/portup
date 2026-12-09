//! `clean`: free disk space used by old source archives, old binary packages
//! and Flatpak runtimes nothing uses any more.
//!
//! eclean (app-portage/gentoolkit) is first run with `--pretend` as the
//! user to show what would go; the real run needs root.

use std::path::PathBuf;

use crate::error::Result;
use crate::runner::{Cmd, CommandRunner};
use crate::system::{dir_size, human_size};
use crate::ui;
use crate::update::Ctx;

struct Target {
    label: &'static str,
    tool: &'static str,
    /// `portageq` query giving the directory.
    query: &'static str,
}

const TARGETS: [Target; 2] = [
    Target {
        label: "Source archives (DISTDIR)",
        tool: "eclean-dist",
        query: "distdir",
    },
    Target {
        label: "Binary packages (PKGDIR)",
        tool: "eclean-pkg",
        query: "pkgdir",
    },
];

/// The "Total space ... would be freed" line, or "already clean".
pub fn pretend_summary(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| l.contains("would be freed") || l.contains("already clean"))
        .map(|l| {
            let l = l.trim_start_matches(">>>").trim();
            // " [    1.0 M ] Total space from 6 files..." -> "1.0 M: Total space..."
            match l.strip_prefix('[').and_then(|r| r.split_once(']')) {
                Some((size, rest)) => format!("{} ({})", rest.trim(), size.trim()),
                None => l.to_string(),
            }
        })
}

fn nothing_to_do(text: &str) -> bool {
    text.contains("already clean")
}

fn portage_dir(r: &dyn CommandRunner, query: &str) -> Result<PathBuf> {
    let cmd = Cmd::new("portageq").arg(query);
    let out = r.output(&cmd)?.check(&cmd)?;
    Ok(PathBuf::from(out.stdout.trim()))
}

pub fn run(ctx: &Ctx) -> Result<()> {
    if ctx.dry_run {
        println!("Dry run: nothing will be deleted. `--pretend` runs still show what would go.");
    }
    let mut dirs = Vec::new();
    for t in &TARGETS {
        dirs.push(portage_dir(ctx.r, t.query)?);
    }
    let before: Vec<u64> = dirs.iter().map(|d| dir_size(d)).collect();

    for (t, dir) in TARGETS.iter().zip(&dirs) {
        ui::heading(&format!("{} in {}", t.label, dir.display()));
        let pretend = Cmd::new(t.tool)
            .args(["--deep", "--pretend"])
            .env("LC_ALL", "C");
        let out = ctx.probe(&pretend)?.check(&pretend)?;
        let text = format!("{}{}", out.stdout, out.stderr);
        if nothing_to_do(&text) {
            ui::info("Already clean.");
            continue;
        }
        // The list of files, without eclean's ">>>" progress lines.
        for l in text
            .lines()
            .filter(|l| l.trim_start().starts_with('[') && !l.contains("would be freed"))
        {
            println!("    {}", l.trim());
        }
        if let Some(s) = pretend_summary(&text) {
            ui::info(&s);
        }
        if ctx.ask(&format!("Delete these with {}?", t.tool), true) {
            ctx.exec(&Cmd::new(t.tool).arg("--deep").sudo())?;
        }
    }

    let have_flatpak =
        crate::terminal::find_in_path("flatpak", std::env::var("PATH").ok().as_deref());
    if ctx.cfg.include_flatpak && have_flatpak {
        ui::heading("Unused Flatpak runtimes");
        // flatpak lists what it will remove and asks by itself.
        ctx.exec(&Cmd::new("flatpak").args(["uninstall", "--unused"]))?;
    }

    ui::heading("Disk usage");
    for ((t, dir), b) in TARGETS.iter().zip(&dirs).zip(&before) {
        let after = if ctx.dry_run { *b } else { dir_size(dir) };
        let freed = b.saturating_sub(after);
        ui::info(&format!(
            "{:<28} {:>10} -> {:>10}  (freed {})",
            t.label,
            human_size(*b),
            human_size(after),
            human_size(freed)
        ));
    }
    if ctx.dry_run {
        ui::info("(dry run: sizes are unchanged)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::runner::fake::{FakeRunner, fixture};
    use crate::system::SysPaths;
    use crate::update::ScriptedPrompt;

    #[test]
    fn summaries_from_real_output() {
        assert_eq!(
            pretend_summary(&fixture("real-eclean-dist-deep-pretend.txt")).as_deref(),
            Some("Total space from 6 files would be freed in the distfiles directory (1.0 M)")
        );
        let clean = fixture("real-eclean-pkg-deep-pretend-clean.txt");
        assert!(nothing_to_do(&clean));
    }

    fn runner(dir: &std::path::Path) -> FakeRunner {
        FakeRunner::new()
            .respond_text("portageq distdir", &format!("{}\n", dir.display()), 0)
            .respond_text("portageq pkgdir", &format!("{}\n", dir.display()), 0)
            .respond(
                "eclean-dist --deep --pretend",
                Some("real-eclean-dist-deep-pretend.txt"),
                None,
                0,
            )
            .respond(
                "eclean-pkg --deep --pretend",
                Some("real-eclean-pkg-deep-pretend-clean.txt"),
                None,
                0,
            )
    }

    fn ctx<'a>(r: &'a FakeRunner, cfg: &'a Config, p: &'a ScriptedPrompt, dry: bool) -> Ctx<'a> {
        Ctx {
            r,
            cfg,
            prompt: p,
            paths: SysPaths::default(),
            dry_run: dry,
            exe: String::new(),
            state_path: PathBuf::new(),
        }
    }

    #[test]
    fn real_clean_runs_only_what_is_needed() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let r = runner(d.path());
        let cfg = Config::default();
        let p = ScriptedPrompt::new(&[true]);
        assert!(run(&ctx(&r, &cfg, &p, false)).is_ok());
        let calls = r.calls.borrow();
        let changing: Vec<&String> = calls
            .iter()
            .filter(|c| !c.contains("--pretend") && !c.starts_with("portageq"))
            .collect();
        // eclean-pkg had nothing to do, so it is not run for real.
        assert_eq!(
            changing,
            vec!["sudo eclean-dist --deep", "flatpak uninstall --unused"]
        );
        Ok(())
    }

    #[test]
    fn dry_run_only_pretends() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let r = runner(d.path());
        let cfg = Config::default();
        let p = ScriptedPrompt::new(&[]);
        assert!(run(&ctx(&r, &cfg, &p, true)).is_ok());
        assert!(
            r.calls
                .borrow()
                .iter()
                .all(|c| c.contains("--pretend") || c.starts_with("portageq"))
        );
        Ok(())
    }
}
