//! `update`: the interactive full update.
//!
//! Each step says what it is about to do, shows the exact command, and asks
//! before running it. Privileged commands go through `sudo` in the user's
//! terminal; this program never sees or stores a password. With `--dry-run`
//! nothing is changed: read-only queries still run (so the preview is
//! accurate) and every other command is printed instead of executed.

use std::collections::BTreeSet;

use crate::check;
use crate::config::Config;
use crate::emerge::{self, ChangeKind};
use crate::error::{Error, Result};
use crate::runner::{Cmd, CommandRunner, Output};
use crate::services;
use crate::state::State;
use crate::system::{self, SysPaths};
use crate::ui;

pub trait Prompt {
    fn confirm(&self, question: &str, default: bool) -> bool;
}

pub struct TerminalPrompt;

impl Prompt for TerminalPrompt {
    fn confirm(&self, question: &str, default: bool) -> bool {
        ui::confirm(question, default)
    }
}

/// Answers questions from a list (tests).
#[cfg(test)]
#[derive(Default)]
pub struct ScriptedPrompt {
    pub answers: std::cell::RefCell<std::collections::VecDeque<bool>>,
    pub asked: std::cell::RefCell<Vec<String>>,
}

#[cfg(test)]
impl ScriptedPrompt {
    pub fn new(answers: &[bool]) -> Self {
        ScriptedPrompt {
            answers: std::cell::RefCell::new(answers.iter().copied().collect()),
            asked: std::cell::RefCell::new(Vec::new()),
        }
    }
}

#[cfg(test)]
impl Prompt for ScriptedPrompt {
    fn confirm(&self, question: &str, default: bool) -> bool {
        self.asked.borrow_mut().push(question.to_string());
        self.answers.borrow_mut().pop_front().unwrap_or(default)
    }
}

pub struct Ctx<'a> {
    pub r: &'a dyn CommandRunner,
    pub cfg: &'a Config,
    pub prompt: &'a dyn Prompt,
    pub paths: SysPaths,
    pub dry_run: bool,
    /// Our own executable, for the root-side process scan.
    pub exe: String,
    /// Where the time of the last @world update is recorded.
    pub state_path: std::path::PathBuf,
}

impl Ctx<'_> {
    /// Run a command that changes the system, attached to the terminal.
    pub fn exec(&self, cmd: &Cmd) -> Result<Option<i32>> {
        if self.dry_run {
            println!("    [dry-run] would run: {}", cmd.display());
            return Ok(Some(0));
        }
        ui::show_cmd(cmd);
        self.r.interactive(cmd)
    }

    /// Run a read-only query and capture its output.
    pub fn probe(&self, cmd: &Cmd) -> Result<Output> {
        if self.dry_run {
            println!("    [read-only] {}", cmd.display());
        }
        self.r.output(cmd)
    }

    pub fn ask(&self, question: &str, default: bool) -> bool {
        if self.dry_run {
            println!("    [dry-run] would ask: {question}");
            return true;
        }
        self.prompt.confirm(question, default)
    }

    /// Read-only query that needs root. `sudo -v` runs first, in the
    /// terminal, so any password prompt is visible; then the query runs
    /// with `sudo -n` and its output is captured. `None` in dry-run.
    pub fn sudo_query(&self, cmd: Cmd) -> Result<Option<Output>> {
        let full = cmd.sudo_noninteractive();
        if self.dry_run {
            println!(
                "    [dry-run] would run (read-only, as root): {}",
                full.display()
            );
            return Ok(None);
        }
        let validate = Cmd::new("sudo").arg("-v");
        if self.r.interactive(&validate)? != Some(0) {
            return Err(Error::Other(format!(
                "`{}` failed: cannot run `{}`",
                validate.display(),
                full.display()
            )));
        }
        ui::show_cmd(&full);
        self.r.output(&full).map(Some)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub stopped_early: bool,
    pub world_ok: bool,
    pub reboot_reasons: Vec<String>,
    pub notes: Vec<String>,
}

const STEPS: usize = 9;

fn step(n: usize, title: &str) {
    ui::heading(&format!("[{n}/{STEPS}] {title}"));
}

pub fn world_cmd(cfg: &Config) -> Cmd {
    // EMERGE_DEFAULT_OPTS from make.conf applies on its own; never add
    // --quiet so the user sees the build output.
    Cmd::new("emerge")
        .args(["-avuDN", "--with-bdeps=y", "@world"])
        .args(cfg.extra_emerge_args.iter().cloned())
        .sudo()
}

pub fn run(ctx: &Ctx) -> Result<Outcome> {
    let mut out = Outcome::default();
    if ctx.dry_run {
        println!(
            "Dry run: nothing will be changed. Read-only queries still run so the preview is accurate."
        );
    }

    // a. News first: it often explains manual steps needed for this update.
    step(1, "Gentoo news");
    if !news_step(ctx)? {
        out.stopped_early = true;
        println!("Update stopped. Run it again once you have dealt with the news.");
        return Ok(out);
    }

    // b. @world
    step(2, "Update @world");
    let before = system::snapshot(&ctx.paths.vdb);
    let mut changed: Vec<String> = Vec::new();
    if ctx.dry_run {
        // Use the pretend list as the set of packages that would change.
        println!(
            "    [read-only] {}",
            check::world_pretend_cmd(ctx.cfg).display()
        );
        let plan = check::portage(ctx.r, ctx.cfg)?;
        print_plan(&plan);
        changed = plan
            .packages
            .iter()
            .filter(|p| p.kind != ChangeKind::Rebuild)
            .map(|p| p.package.clone())
            .collect();
        ctx.ask("Update all packages in @world now?", true);
        ctx.exec(&world_cmd(ctx.cfg))?;
        out.world_ok = true;
    } else if ctx.ask("Update all packages in @world now?", true) {
        let code = ctx.exec(&world_cmd(ctx.cfg))?;
        if code == Some(0) {
            out.world_ok = true;
            record_world_update(&ctx.state_path);
        } else {
            ui::warn(&format!(
                "`{}` exited with {}",
                world_cmd(ctx.cfg).display(),
                code.map_or("a signal".to_string(), |c| format!("code {c}"))
            ));
            if !ctx.ask("Continue with the remaining steps?", false) {
                out.stopped_early = true;
                return Ok(out);
            }
        }
        changed = system::changed(&before, &system::snapshot(&ctx.paths.vdb));
        if !changed.is_empty() {
            ui::info(&format!("{} package(s) changed.", changed.len()));
        }
    } else {
        ui::info("Skipped.");
    }
    let kernel_changed = changed.iter().any(|c| system::is_kernel_package(c));

    // c. Preserved libraries
    step(3, "Preserved libraries");
    preserved_step(ctx)?;

    // d. Kernel modules
    step(4, "Kernel modules");
    let module_pkgs: Vec<&String> = changed
        .iter()
        .filter(|c| system::builds_modules(&ctx.paths.vdb, c, &before))
        .collect();
    if kernel_changed || !module_pkgs.is_empty() {
        if kernel_changed {
            ui::info("The kernel package changed.");
        }
        for m in &module_pkgs {
            ui::info(&format!("Module package changed: {m}"));
        }
        if ctx.ask(
            "Rebuild out-of-tree kernel modules (@module-rebuild)?",
            true,
        ) {
            ctx.exec(&Cmd::new("emerge").arg("@module-rebuild").sudo())?;
        }
    } else {
        ui::info("No kernel or module package changed; nothing to do.");
    }

    // e. depclean
    step(5, "Remove packages that are no longer needed (depclean)");
    if out.world_ok {
        depclean_step(ctx)?;
    } else {
        ui::info("Skipped: depclean is only safe after a complete @world update.");
    }

    // f. Config files
    step(6, "Configuration file updates");
    config_step(ctx)?;

    // g. Flatpak
    step(7, "Flatpak");
    let have_flatpak =
        crate::terminal::find_in_path("flatpak", std::env::var("PATH").ok().as_deref());
    if ctx.cfg.include_flatpak && !have_flatpak {
        ui::info("Flatpak is not installed; nothing to do.");
    } else if ctx.cfg.include_flatpak {
        if ctx.ask("Update Flatpak apps and runtimes (system and user)?", true) {
            ctx.exec(&Cmd::new("flatpak").arg("update"))?;
            ctx.exec(&Cmd::new("flatpak").args(["uninstall", "--unused"]))?;
        }
    } else {
        ui::info("Disabled in the config (include_flatpak = false).");
    }

    // h. Kernel / boot loader
    step(8, "Kernel and boot loader");
    kernel_step(ctx, kernel_changed, &mut out)?;

    // i. Services
    step(9, "Programs still using replaced libraries");
    services_step(ctx, &mut out)?;

    ui::heading("Summary");
    if out.reboot_reasons.is_empty() {
        ui::info("No reboot needed.");
    } else {
        println!("    \x1b[1mA reboot is recommended:\x1b[0m");
        for r in &out.reboot_reasons {
            ui::info(&format!("  - {r}"));
        }
    }
    for n in &out.notes {
        ui::info(n);
    }
    Ok(out)
}

/// Returns false when the user wants to stop.
fn news_step(ctx: &Ctx) -> Result<bool> {
    let count_cmd = Cmd::new("eselect").args(["news", "count", "new"]);
    let count: u32 = ctx
        .probe(&count_cmd)?
        .check(&count_cmd)?
        .stdout
        .trim()
        .parse()
        .unwrap_or(0);
    if count == 0 {
        ui::info("No unread news.");
        return Ok(true);
    }
    ui::info(&format!(
        "{count} unread news item(s). Read them before updating."
    ));
    let read = Cmd::new("eselect").args(["news", "read", "new"]);
    if ctx.dry_run {
        println!(
            "    [dry-run] would run: {} (in a pager; marks the items as read)",
            read.display()
        );
    } else {
        let text = ctx.r.output(&read)?.check(&read)?.stdout;
        ui::page(ctx.r, &text)?;
    }
    Ok(ctx.ask("Have you read the news? Continue with the update?", true))
}

fn print_plan(plan: &emerge::Plan) {
    if plan.packages.is_empty() {
        ui::info("Nothing to update in @world.");
    }
    for p in &plan.packages {
        let old = p
            .old_version
            .as_ref()
            .map(|o| format!("{o} -> "))
            .unwrap_or_default();
        ui::info(&format!(
            "{:?}: {} {old}{}",
            p.kind, p.package, p.new_version
        ));
    }
    for a in &plan.attention {
        ui::warn(&format!("{}: {}", a.kind.label(), a.detail));
    }
}

fn record_world_update(path: &std::path::Path) {
    let mut st = State::load(path).ok().flatten().unwrap_or_default();
    st.last_world_update = Some(crate::state::now());
    if let Err(e) = st.save(path) {
        ui::warn(&format!("could not record the update time: {e}"));
    }
}

fn preserved_step(ctx: &Ctx) -> Result<()> {
    let path = &ctx.paths.preserved_registry;
    let rebuild = Cmd::new("emerge").arg("@preserved-rebuild").sudo();
    let pending = match std::fs::read_to_string(path) {
        Ok(text) => Some(system::registry_has_entries(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            ui::info(&format!("{} is readable by root only.", path.display()));
            let cat = Cmd::new("cat").arg(path.display().to_string());
            match ctx.sudo_query(cat.clone())? {
                Some(o) => match o.check(&cat.sudo_noninteractive()) {
                    Ok(o) => Some(system::registry_has_entries(&o.stdout)),
                    Err(e) => {
                        ui::warn(&e.to_string());
                        None
                    }
                },
                None => None,
            }
        }
        Err(e) => return Err(Error::io(path, e)),
    };
    match pending {
        Some(false) => ui::info("Portage reports no preserved libraries."),
        Some(true) => {
            ui::info("Portage kept old libraries that some packages still link to.");
            if ctx.ask("Rebuild those packages (@preserved-rebuild)?", true) {
                ctx.exec(&rebuild)?;
            }
        }
        None if ctx.dry_run => {
            println!(
                "    [dry-run] if libraries are listed, would run: {}",
                rebuild.display()
            );
        }
        None => {
            if ctx.ask(
                "Could not read the preserved-libs registry. Run @preserved-rebuild anyway?",
                false,
            ) {
                ctx.exec(&rebuild)?;
            }
        }
    }
    Ok(())
}

fn depclean_step(ctx: &Ctx) -> Result<()> {
    let pretend = Cmd::new("emerge")
        .args(["--pretend", "--depclean"])
        .env("LC_ALL", "C")
        .env("NOCOLOR", "true");
    if !ctx.dry_run {
        ui::info("Calculating which packages are no longer needed...");
    }
    let o = ctx.probe(&pretend)?.check(&pretend)?;
    let count = emerge::depclean_count(&o.stdout);
    if count == Some(0) {
        ui::info("Nothing to remove.");
        return Ok(());
    }
    // "All selected packages: =a/b-1 =c/d-2"
    let selected: Vec<&str> = o
        .stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("All selected packages:"))
        .map(|s| s.split_whitespace().collect())
        .unwrap_or_default();
    ui::info(&format!(
        "{} package(s) would be removed:",
        count.unwrap_or(selected.len())
    ));
    for s in &selected {
        ui::info(&format!("  {}", s.trim_start_matches('=')));
    }
    let mut cmd = Cmd::new("emerge");
    if ctx.cfg.depclean_always_ask {
        cmd = cmd.arg("--ask");
    }
    let cmd = cmd.arg("--depclean").sudo();
    if ctx.ask("Remove them?", false) {
        ctx.exec(&cmd)?;
    }
    Ok(())
}

fn config_step(ctx: &Ctx) -> Result<()> {
    let (protect, mask) = check::config_protect(ctx.r)?;
    let (mut found, unreadable) = check::find_cfg_files(&protect, &mask);
    if unreadable > 0 {
        ui::info(&format!(
            "{unreadable} protected director(ies) are readable by root only; searching as root."
        ));
        let find = Cmd::new("find")
            .args(protect.iter().map(|p| p.display().to_string()))
            .args(["-name", "._cfg????_*"]);
        if let Some(o) = ctx.sudo_query(find)? {
            // find exits 1 when some paths are missing; use what it printed.
            let mut all: BTreeSet<String> = found.into_iter().collect();
            all.extend(
                o.stdout
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .filter(|l| !mask.iter().any(|m| std::path::Path::new(l).starts_with(m)))
                    .map(str::to_string),
            );
            found = all.into_iter().collect();
        }
    }
    let dispatch = Cmd::new("dispatch-conf").sudo();
    if found.is_empty() {
        ui::info("No configuration files waiting to be merged.");
        if ctx.dry_run && unreadable > 0 {
            println!(
                "    [dry-run] if any are found, would run: {}",
                dispatch.display()
            );
        }
        return Ok(());
    }
    ui::info(&format!("{} file(s) to review:", found.len()));
    for f in &found {
        ui::info(&format!("  {f}"));
    }
    if ctx.ask("Review them with dispatch-conf now?", true) {
        ctx.exec(&dispatch)?;
    }
    Ok(())
}

fn kernel_step(ctx: &Ctx, kernel_changed: bool, out: &mut Outcome) -> Result<()> {
    let newer = system::reboot_for_kernel(&ctx.paths);
    if !kernel_changed && newer.is_none() {
        ui::info("Running the newest installed kernel.");
        return Ok(());
    }
    if ctx.dry_run && kernel_changed && newer.is_none() {
        ui::info(
            "A kernel package would be updated. After the real update, this step checks that the boot loader has an entry for it.",
        );
        out.reboot_reasons
            .push("a new kernel would be installed".into());
        return Ok(());
    }
    let Some(release) = newer.or_else(|| system::newest_installed_kernel(&ctx.paths.modules))
    else {
        return Ok(());
    };
    let running = system::running_kernel(&ctx.paths.osrelease).unwrap_or_default();
    if release != running {
        out.reboot_reasons.push(format!(
            "kernel {release} is installed, {running} is running"
        ));
    }

    let grub = &ctx.paths.grub_cfg;
    let grub_s = grub.display().to_string();
    let referenced = match std::fs::read_to_string(grub) {
        Ok(text) => Some(text.contains(&release)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            ui::info(&format!(
                "{grub_s} not found: if you use another boot loader, make sure it has an entry for {release}."
            ));
            return Ok(());
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            match ctx.sudo_query(Cmd::new("grep").args(["-qF", &release, &grub_s]))? {
                // grep: 0 found, 1 not found, 2 error.
                Some(o) if o.code == Some(0) => Some(true),
                Some(o) if o.code == Some(1) => Some(false),
                Some(o) => {
                    ui::warn(&format!(
                        "could not search {grub_s} (exit code {:?})",
                        o.code
                    ));
                    None
                }
                None => None,
            }
        }
        Err(e) => return Err(Error::io(grub, e)),
    };
    let mkconfig = Cmd::new("grub-mkconfig").args(["-o", &grub_s]).sudo();
    match referenced {
        Some(true) => ui::info(&format!("{grub_s} has an entry for {release}.")),
        Some(false) => {
            ui::warn(&format!("{grub_s} does not mention {release}."));
            if ctx.ask("Regenerate it with grub-mkconfig?", true) {
                ctx.exec(&mkconfig)?;
            }
        }
        None if ctx.dry_run => println!(
            "    [dry-run] if {release} is missing from it, would run: {}",
            mkconfig.display()
        ),
        None => {}
    }
    Ok(())
}

fn services_step(ctx: &Ctx, out: &mut Outcome) -> Result<()> {
    let mut scan = services::scan(&ctx.paths.proc_root);
    let mut partial = scan.unreadable > 0;
    if scan.unreadable > 0 {
        ui::info(&format!(
            "{} process(es) belong to other users; scanning them as root.",
            scan.unreadable
        ));
        let cmd = Cmd::new(ctx.exe.clone()).arg("scan-deleted");
        match ctx.sudo_query(cmd) {
            Ok(Some(o)) if o.success() => match serde_json::from_str(&o.stdout) {
                Ok(s) => {
                    scan = s;
                    partial = false;
                }
                Err(e) => ui::warn(&format!("could not read the root scan: {e}")),
            },
            Ok(Some(o)) => ui::warn(&format!(
                "root scan failed (exit code {:?}); showing your own processes only",
                o.code
            )),
            Ok(None) => {}
            Err(e) => ui::warn(&format!("{e}; showing your own processes only")),
        }
    }
    let advice = services::advise(&scan);
    if advice == services::Advice::default() {
        ui::info(if partial {
            "None of your own programs uses replaced files (system processes not checked)."
        } else {
            "No running program uses replaced files."
        });
        return Ok(());
    }
    if !advice.system_services.is_empty() {
        ui::info("System services to restart:");
        ui::info(&format!(
            "  sudo systemctl restart {}",
            advice.system_services.join(" ")
        ));
    }
    if !advice.user_services.is_empty() {
        ui::info("Your services to restart:");
        ui::info(&format!(
            "  systemctl --user restart {}",
            advice.user_services.join(" ")
        ));
    }
    if !advice.apps.is_empty() {
        ui::info(&format!(
            "Applications to restart: {}",
            advice.apps.join(", ")
        ));
    }
    if !advice.other_commands.is_empty() {
        ui::info(&format!(
            "Other programs using old files: {}",
            advice.other_commands.join(", ")
        ));
    }
    out.reboot_reasons.extend(advice.reboot_reasons);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::FakeRunner;
    use std::path::Path;

    const WORLD_PRETEND: &str = "emerge -puDN --with-bdeps=y --color=n @world";
    const DEPCLEAN: &str = "emerge --pretend --depclean";
    const PORTAGEQ: &str = "portageq envvar CONFIG_PROTECT CONFIG_PROTECT_MASK";

    struct Env {
        _dir: tempfile::TempDir,
        paths: SysPaths,
    }

    fn env() -> std::io::Result<Env> {
        let dir = tempfile::tempdir()?;
        let p = |s: &str| dir.path().join(s);
        std::fs::create_dir_all(p("vdb/app-misc/jq-1.8.2"))?;
        std::fs::create_dir_all(p("modules/6.18.67-gentoo-dist-bin/kernel"))?;
        std::fs::create_dir_all(p("proc"))?;
        std::fs::write(p("osrelease"), "6.18.67-gentoo-dist-bin\n")?;
        std::fs::write(p("registry"), "{}")?;
        let paths = SysPaths {
            vdb: p("vdb"),
            modules: p("modules"),
            proc_root: p("proc"),
            grub_cfg: p("grub.cfg"),
            preserved_registry: p("registry"),
            osrelease: p("osrelease"),
            sync_timestamp: p("timestamp.chk"),
        };
        Ok(Env { _dir: dir, paths })
    }

    fn base_runner(news: &str) -> FakeRunner {
        FakeRunner::new()
            .respond_text("eselect news count new", news, 0)
            .respond_text("eselect news read new", "Title: hello\n", 0)
            .respond(
                WORLD_PRETEND,
                Some("synthetic-emerge-upgrades.txt"),
                None,
                0,
            )
            .respond(DEPCLEAN, Some("real-emerge-depclean-pretend.txt"), None, 0)
            .respond_text(PORTAGEQ, "/nonexistent-etc\n\n", 0)
    }

    fn ctx<'a>(
        r: &'a FakeRunner,
        cfg: &'a Config,
        prompt: &'a dyn Prompt,
        paths: &SysPaths,
        dry_run: bool,
    ) -> Ctx<'a> {
        Ctx {
            r,
            cfg,
            prompt,
            paths: paths.clone(),
            dry_run,
            exe: "/usr/bin/gentoo-update".into(),
            state_path: paths.vdb.with_file_name("state.json"),
        }
    }

    fn calls(r: &FakeRunner) -> Vec<String> {
        r.calls.borrow().clone()
    }

    #[test]
    fn dry_run_runs_nothing_privileged() -> Result<()> {
        let e = env().map_err(|e| Error::io(Path::new("tmp"), e))?;
        let r = base_runner("2\n");
        let cfg = Config::default();
        let prompt = ScriptedPrompt::new(&[]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, true))?;
        assert!(!out.stopped_early);
        // Only read-only queries reached the runner, never sudo, never
        // `eselect news read` (which marks news as read).
        assert_eq!(
            calls(&r),
            vec!["eselect news count new", WORLD_PRETEND, DEPCLEAN, PORTAGEQ,]
        );
        assert!(prompt.asked.borrow().is_empty(), "dry-run never prompts");
        // The pretend list contains a kernel upgrade.
        assert_eq!(out.reboot_reasons, vec!["a new kernel would be installed"]);
        Ok(())
    }

    #[test]
    fn full_update_order() -> Result<()> {
        let e = env().map_err(|e| Error::io(Path::new("tmp"), e))?;
        let r = base_runner("0\n");
        let cfg = Config::default();
        // world: yes; depclean remove: yes; flatpak: yes.
        let prompt = ScriptedPrompt::new(&[true, true, true]);
        let c = ctx(&r, &cfg, &prompt, &e.paths, false);
        let out = run(&c)?;
        assert!(out.world_ok);
        let st = State::load(&c.state_path)?;
        assert!(st.and_then(|s| s.last_world_update).is_some());
        let interactive: Vec<String> = calls(&r)
            .into_iter()
            .filter(|c| c.starts_with("sudo") || c.starts_with("flatpak"))
            .collect();
        assert_eq!(
            interactive,
            vec![
                "sudo emerge -avuDN --with-bdeps=y @world",
                "sudo emerge --ask --depclean",
                "flatpak update",
                "flatpak uninstall --unused",
            ]
        );
        assert!(out.reboot_reasons.is_empty());
        Ok(())
    }

    #[test]
    fn unread_news_and_user_stops() -> Result<()> {
        let e = env().map_err(|e| Error::io(Path::new("tmp"), e))?;
        let r = base_runner("1\n");
        let cfg = Config::default();
        let prompt = ScriptedPrompt::new(&[false]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        assert!(out.stopped_early);
        let c = calls(&r);
        assert_eq!(&c[..2], ["eselect news count new", "eselect news read new"]);
        assert!(!c.iter().any(|c| c.contains("emerge")), "{c:?}");
        Ok(())
    }

    #[test]
    fn failed_world_skips_depclean_and_can_stop() -> Result<()> {
        let e = env().map_err(|e| Error::io(Path::new("tmp"), e))?;
        let r = base_runner("0\n").interactive_code("sudo emerge -avuDN --with-bdeps=y @world", 1);
        let cfg = Config::default();
        // world: yes; continue after failure: yes; flatpak: no.
        let prompt = ScriptedPrompt::new(&[true, true, false]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        assert!(!out.world_ok);
        assert!(!calls(&r).iter().any(|c| c.contains("depclean")));
        Ok(())
    }

    #[test]
    fn preserved_libs_and_grub() -> Result<()> {
        let e = env().map_err(|e| Error::io(Path::new("tmp"), e))?;
        std::fs::write(&e.paths.preserved_registry, r#"{"dev-libs/icu:0": []}"#)
            .map_err(|er| Error::io(&e.paths.preserved_registry, er))?;
        // A newer kernel is installed but grub.cfg only knows the old one.
        std::fs::create_dir_all(e.paths.modules.join("6.18.70-gentoo-dist-bin/kernel"))
            .map_err(|er| Error::io(&e.paths.modules, er))?;
        std::fs::write(&e.paths.grub_cfg, "linux /kernel-6.18.67-gentoo-dist-bin\n")
            .map_err(|er| Error::io(&e.paths.grub_cfg, er))?;
        let r = base_runner("0\n");
        let cfg = Config {
            include_flatpak: false,
            ..Config::default()
        };
        // world: no; preserved: yes; grub: yes.
        let prompt = ScriptedPrompt::new(&[false, true, true]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        let c = calls(&r);
        assert!(c.contains(&"sudo emerge @preserved-rebuild".to_string()));
        let grub = format!("sudo grub-mkconfig -o {}", e.paths.grub_cfg.display());
        assert!(c.contains(&grub), "{c:?}");
        assert_eq!(
            out.reboot_reasons,
            vec!["kernel 6.18.70-gentoo-dist-bin is installed, 6.18.67-gentoo-dist-bin is running"]
        );
        Ok(())
    }
}
