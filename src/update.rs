//! `update`: the full update, step by step, in the user's terminal.
//!
//! The flow follows Arch-Update's (see the README for the comparison):
//!
//! 1. Look for updates with a fresh check and list them, then ask once
//!    whether to go on. Nothing to update skips straight to step 4.
//! 2. Unread news: list it and offer to read items by number.
//! 3. Update Portage (`emerge --ask` shows its plan and asks by itself),
//!    then, without asking again, `@preserved-rebuild` and `@module-rebuild`
//!    when Portage needs them; then Flatpak (`flatpak update` asks itself).
//! 4. Housekeeping. Each step asks only when there is something to do:
//!    unneeded packages, unused Flatpak runtimes, old source archives and
//!    binary packages, configuration files to merge, a reboot for a new
//!    kernel, and services still using replaced libraries.
//!
//! Privileged commands run through sudo (or doas, sudo-rs, run0) in the
//! terminal, so the password prompt and the command are always visible;
//! this program never sees or stores a password. With `--dry-run` nothing
//! is changed: read-only queries still run so the preview is accurate, and
//! every other command is printed instead of executed.

use std::collections::BTreeSet;
use std::path::Path;

use crate::check;
use crate::clean;
use crate::config::Config;
use crate::emerge::{self, ChangeKind};
use crate::error::{Error, Result};
use crate::news;
use crate::runner::{Cmd, CommandRunner, Elevate, Output};
use crate::services;
use crate::state::State;
use crate::system::{self, SysPaths};
use crate::ui;

pub trait Prompt {
    /// Yes/no question; an empty answer picks `default`.
    fn confirm(&self, question: &str, default: bool) -> bool;
    /// Free-form answer (news and service selection).
    fn line(&self, question: &str) -> String;
}

pub struct TerminalPrompt;

impl Prompt for TerminalPrompt {
    fn confirm(&self, question: &str, default: bool) -> bool {
        ui::confirm(question, default)
    }

    fn line(&self, question: &str) -> String {
        ui::read_line(question)
    }
}

/// Answers questions from lists (tests).
#[cfg(test)]
#[derive(Default)]
pub struct ScriptedPrompt {
    pub answers: std::cell::RefCell<std::collections::VecDeque<bool>>,
    pub lines: std::cell::RefCell<std::collections::VecDeque<String>>,
    pub asked: std::cell::RefCell<Vec<String>>,
}

#[cfg(test)]
impl ScriptedPrompt {
    pub fn new(answers: &[bool]) -> Self {
        ScriptedPrompt {
            answers: std::cell::RefCell::new(answers.iter().copied().collect()),
            ..Default::default()
        }
    }

    pub fn with_lines(self, lines: &[&str]) -> Self {
        *self.lines.borrow_mut() = lines.iter().map(|s| s.to_string()).collect();
        self
    }
}

#[cfg(test)]
impl Prompt for ScriptedPrompt {
    fn confirm(&self, question: &str, default: bool) -> bool {
        self.asked.borrow_mut().push(question.to_string());
        self.answers.borrow_mut().pop_front().unwrap_or(default)
    }

    fn line(&self, question: &str) -> String {
        self.asked.borrow_mut().push(question.to_string());
        self.lines.borrow_mut().pop_front().unwrap_or_default()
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
    /// The state file: refreshed by the check at the start, and where the
    /// time of the last @world update is recorded.
    pub state_path: std::path::PathBuf,
    /// sudo, doas...
    pub elevate: Elevate,
    /// `--live`: also rebuild live (-9999) packages with @live-rebuild.
    pub live: bool,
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
        self.r.output(cmd)
    }

    /// `cmd` run as root.
    pub fn root(&self, cmd: Cmd) -> Cmd {
        cmd.elevate(self.elevate)
    }

    pub fn ask(&self, question: &str, default: bool) -> bool {
        if self.dry_run {
            println!("    [dry-run] would ask: {question}");
            return true;
        }
        self.prompt.confirm(question, default)
    }

    /// A free-form question; in dry-run the answer is empty.
    pub fn line(&self, question: &str) -> String {
        if self.dry_run {
            println!("    [dry-run] would ask: {question}");
            return String::new();
        }
        self.prompt.line(question)
    }

    /// Read-only query that needs root. The privilege tool asks for the
    /// password in the terminal; only the query's stdout is captured.
    /// `None` in dry-run.
    pub fn root_query(&self, cmd: Cmd) -> Result<Option<Output>> {
        let full = self.root(cmd);
        if self.dry_run {
            println!(
                "    [dry-run] would run (read-only, as root): {}",
                full.display()
            );
            return Ok(None);
        }
        ui::show_cmd(&full);
        self.r.output_tty(&full).map(Some)
    }
}

/// Why an update stopped before the end. Exit codes follow Arch-Update's
/// where the meaning is the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The user answered no to "Proceed with update?".
    Declined,
    /// emerge failed.
    Failed,
    /// Another update is running and the user chose not to go on.
    Locked,
}

impl Stop {
    pub fn exit_code(self) -> u8 {
        match self {
            Stop::Declined => 4,
            Stop::Failed => 5,
            Stop::Locked => 17,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub stop: Option<Stop>,
    /// The @world update ran and succeeded.
    pub world_ok: bool,
    pub reboot_reasons: Vec<String>,
    /// A reboot was started.
    pub rebooting: bool,
}

pub enum Lock {
    /// We hold the lock until the file is dropped.
    Held { _file: std::fs::File },
    /// Another update holds it and the user chose to go on anyway.
    Shared,
    /// Another update holds it and the user chose to stop.
    Declined,
}

/// Only one update at a time; a second one warns and asks.
pub fn lock(path: &Path, prompt: &dyn Prompt) -> Result<Lock> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| Error::io(path, e))?;
    match file.try_lock() {
        Ok(()) => Ok(Lock::Held { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => {
            ui::warn("Another portup update is already running.");
            if prompt.confirm("Proceed anyway?", false) {
                Ok(Lock::Shared)
            } else {
                ui::error("The update has been aborted.");
                Ok(Lock::Declined)
            }
        }
        Err(std::fs::TryLockError::Error(e)) => Err(Error::io(path, e)),
    }
}

pub fn world_cmd(cfg: &Config, live: bool) -> Cmd {
    // EMERGE_DEFAULT_OPTS from make.conf applies on its own; never add
    // --quiet so the user sees the build output. --ask: emerge shows what
    // it is going to do and asks, like pacman does for Arch-Update.
    let mut cmd = Cmd::new("emerge").args(["-avuDN", "--with-bdeps=y", "@world"]);
    if live {
        cmd = cmd.arg("@live-rebuild");
    }
    cmd.args(cfg.extra_emerge_args.iter().cloned())
}

pub fn run(ctx: &Ctx) -> Result<Outcome> {
    let mut out = Outcome::default();
    if ctx.dry_run {
        println!(
            "Dry run: nothing will be changed. Read-only queries still run so the preview is accurate."
        );
    }

    // 1. What is pending, from a fresh check (also refreshes the tray).
    ui::heading("Looking for updates (this can take a minute)");
    let previous = State::load(&ctx.state_path).ok().flatten();
    let st = check::run(ctx.r, ctx.cfg, previous.as_ref());
    if !ctx.dry_run
        && let Err(e) = st.save(&ctx.state_path)
    {
        ui::warn(&format!("could not save the check result: {e}"));
    }
    let portage_failed = st.errors.iter().any(|e| e.starts_with("Portage:"));
    for e in &st.errors {
        ui::warn(e.lines().next().unwrap_or(e));
    }
    print_pending(&st, ctx.live);
    let portage_pending =
        !st.portage.is_empty() || !st.attention.is_empty() || portage_failed || ctx.live;
    let pending = portage_pending || !st.flatpak.is_empty();

    if !pending {
        ui::done("No update available.");
        news_step(ctx, &st);
    } else {
        if !ctx.ask("Proceed with update?", true) {
            ui::error("The update has been aborted.");
            out.stop = Some(Stop::Declined);
            return Ok(out);
        }

        // 2. News, which often describes manual steps for this very update.
        news_step(ctx, &st);

        // 3. Portage, then what Portage needs right after, then Flatpak.
        let mut changed: Vec<String> = Vec::new();
        let before = system::snapshot(&ctx.paths.vdb);
        if portage_pending {
            ui::heading("Updating packages");
            let world = ctx.root(world_cmd(ctx.cfg, ctx.live));
            let code = ctx.exec(&world)?;
            if code != Some(0) {
                ui::error(&format!(
                    "`{}` exited with {}. The update has been aborted.",
                    world.display(),
                    code.map_or("a signal".to_string(), |c| format!("code {c}"))
                ));
                out.stop = Some(Stop::Failed);
                return Ok(out);
            }
            out.world_ok = true;
            if ctx.dry_run {
                // The pretend list stands in for what would change.
                changed = st
                    .portage
                    .iter()
                    .filter(|p| p.kind != ChangeKind::Rebuild)
                    .map(|p| p.package.clone())
                    .collect();
            } else {
                record_world_update(&ctx.state_path);
                changed = system::changed(&before, &system::snapshot(&ctx.paths.vdb));
                if !changed.is_empty() {
                    ui::info(&format!("{} package(s) changed.", changed.len()));
                }
            }
            preserved_step(ctx)?;
            modules_step(ctx, &changed, &before)?;
        }
        if !st.flatpak.is_empty() {
            ui::heading("Updating Flatpak apps and runtimes");
            if ctx.exec(&Cmd::new("flatpak").arg("update"))? != Some(0) {
                ui::warn("`flatpak update` failed; the other steps go on.");
            }
        }
        if out.world_ok {
            ui::done("The update has been applied.");
        }
        let kernel_changed = changed.iter().any(|c| system::is_kernel_package(c));
        housekeeping(ctx, &mut out, portage_failed, kernel_changed)?;
        return Ok(out);
    }
    housekeeping(ctx, &mut out, portage_failed, false)?;
    Ok(out)
}

/// Offer unread news (the check already counted it).
fn news_step(ctx: &Ctx, st: &State) {
    if st.news.unread == 0 && !st.errors.iter().any(|e| e.starts_with("News:")) {
        return;
    }
    if let Err(e) = news::step(ctx, news::Mode::BeforeUpdate, ctx.cfg.news_count) {
        ui::warn(&format!("news: {e}"));
    }
}

/// Step 4. A failing step is reported and the next one still runs.
fn housekeeping(
    ctx: &Ctx,
    out: &mut Outcome,
    portage_failed: bool,
    kernel_changed: bool,
) -> Result<()> {
    let warn = |what: &str, r: Result<()>| {
        if let Err(e) = r {
            ui::warn(&format!("{what}: {e}"));
        }
    };
    // depclean is only safe when @world is consistent: right after a
    // successful update, or when there was nothing to update.
    if out.world_ok || !portage_failed {
        warn("depclean", depclean_step(ctx));
    }
    let have_flatpak =
        crate::terminal::find_in_path("flatpak", std::env::var("PATH").ok().as_deref());
    if ctx.cfg.include_flatpak && have_flatpak {
        ui::heading("Unused Flatpak runtimes");
        // flatpak lists what it would remove and asks by itself, or says
        // there is nothing unused.
        warn(
            "flatpak",
            ctx.exec(&Cmd::new("flatpak").args(["uninstall", "--unused"]))
                .map(|_| ()),
        );
    }
    warn("cleanup", clean::cache_step(ctx));
    warn("configuration files", config_step(ctx));
    match kernel_step(ctx, kernel_changed, out) {
        Ok(()) => {}
        Err(e) => ui::warn(&format!("kernel: {e}")),
    }
    if out.rebooting {
        return Ok(());
    }
    if out.world_ok {
        warn("services", services_step(ctx, out));
    }
    if !out.reboot_reasons.is_empty() {
        ui::heading("A reboot is recommended");
        for r in &out.reboot_reasons {
            ui::info(&format!("- {r}"));
        }
    }
    Ok(())
}

fn print_pending(st: &State, live: bool) {
    let portage = crate::report::portage_lines(st);
    if !portage.is_empty() {
        ui::heading(&format!("Portage ({})", portage.len()));
        for l in portage {
            println!("  {l}");
        }
    }
    if live {
        ui::info("Live (-9999) packages will be rebuilt too (@live-rebuild).");
    }
    for a in &st.attention {
        ui::warn(&format!("{}: {}", a.kind.label(), a.detail));
    }
    let flatpak = crate::report::flatpak_lines(st);
    if !flatpak.is_empty() {
        ui::heading(&format!("Flatpak ({})", flatpak.len()));
        for l in flatpak {
            println!("  {l}");
        }
    }
    println!();
}

fn record_world_update(path: &std::path::Path) {
    let mut st = State::load(path).ok().flatten().unwrap_or_default();
    st.last_world_update = Some(crate::state::now());
    if let Err(e) = st.save(path) {
        ui::warn(&format!("could not record the update time: {e}"));
    }
}

/// `@preserved-rebuild` when Portage kept old libraries. The registry is
/// root-only on most systems; when it cannot be read, the rebuild runs
/// anyway (it does nothing if nothing is preserved).
fn preserved_step(ctx: &Ctx) -> Result<()> {
    let path = &ctx.paths.preserved_registry;
    let pending = match std::fs::read_to_string(path) {
        Ok(text) => Some(system::registry_has_entries(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let cat = Cmd::new("cat").arg(path.display().to_string());
            match ctx.root_query(cat)? {
                Some(o) if o.success() => Some(system::registry_has_entries(&o.stdout)),
                Some(_) => None,
                None => None,
            }
        }
        Err(e) => return Err(Error::io(path, e)),
    };
    if pending == Some(false) {
        return Ok(());
    }
    ui::heading("Rebuilding packages that use preserved libraries");
    if pending.is_none() {
        ui::info("Could not read the preserved-libs registry; running the rebuild to be safe.");
    }
    ctx.exec(&ctx.root(Cmd::new("emerge").arg("@preserved-rebuild")))?;
    Ok(())
}

/// `@module-rebuild` when the kernel or a package building kernel modules
/// changed.
fn modules_step(ctx: &Ctx, changed: &[String], before: &system::Snapshot) -> Result<()> {
    let kernel = changed.iter().any(|c| system::is_kernel_package(c));
    let modules: Vec<&String> = changed
        .iter()
        .filter(|c| system::builds_modules(&ctx.paths.vdb, c, before))
        .collect();
    if !kernel && modules.is_empty() {
        return Ok(());
    }
    ui::heading("Rebuilding out-of-tree kernel modules");
    ctx.exec(&ctx.root(Cmd::new("emerge").arg("@module-rebuild")))?;
    Ok(())
}

fn depclean_step(ctx: &Ctx) -> Result<()> {
    let pretend = Cmd::new("emerge")
        .args(["--pretend", "--depclean"])
        .env("LC_ALL", "C")
        .env("NOCOLOR", "true");
    let o = ctx.probe(&pretend)?.check(&pretend)?;
    let count = emerge::depclean_count(&o.stdout);
    if count == Some(0) {
        ui::done("No unneeded package found.");
        return Ok(());
    }
    // "All selected packages: =a/b-1 =c/d-2"
    let selected: Vec<&str> = o
        .stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("All selected packages:"))
        .map(|s| s.split_whitespace().collect())
        .unwrap_or_default();
    ui::heading(&format!(
        "Packages no longer needed ({})",
        count.unwrap_or(selected.len())
    ));
    for s in &selected {
        ui::info(s.trim_start_matches('='));
    }
    let mut cmd = Cmd::new("emerge");
    if ctx.cfg.depclean_always_ask {
        cmd = cmd.arg("--ask");
    }
    let cmd = ctx.root(cmd.arg("--depclean"));
    if ctx.ask("Would you like to remove them now?", false) {
        ctx.exec(&cmd)?;
    } else {
        ui::info("Nothing was removed.");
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
        if let Some(o) = ctx.root_query(find)? {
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
    if found.is_empty() {
        ui::done("No configuration file waiting to be merged.");
        return Ok(());
    }
    ui::heading(&format!("Configuration files to merge ({})", found.len()));
    for f in &found {
        ui::info(f);
    }
    if ctx.ask(
        "Would you like to process them with dispatch-conf now?",
        true,
    ) {
        ctx.exec(&ctx.root(Cmd::new("dispatch-conf")))?;
    } else {
        ui::warn("The files were not processed. Run `sudo dispatch-conf` soon.");
    }
    Ok(())
}

fn in_container(ctx: &Ctx) -> bool {
    let cmd = Cmd::new("systemd-detect-virt").args(["--container", "--quiet"]);
    ctx.r.output(&cmd).is_ok_and(|o| o.success())
}

fn kernel_step(ctx: &Ctx, kernel_changed: bool, out: &mut Outcome) -> Result<()> {
    if in_container(ctx) {
        return Ok(());
    }
    let newer = system::reboot_for_kernel(&ctx.paths);
    if !kernel_changed && newer.is_none() {
        ui::done("No pending kernel update.");
        return Ok(());
    }
    if ctx.dry_run && newer.is_none() {
        ui::info("A kernel package would be updated; a reboot would then be offered.");
        out.reboot_reasons
            .push("a new kernel would be installed".into());
        return Ok(());
    }
    let Some(release) = newer.or_else(|| system::newest_installed_kernel(&ctx.paths.modules))
    else {
        return Ok(());
    };
    grub_step(ctx, &release)?;
    let running = system::running_kernel(&ctx.paths.osrelease).unwrap_or_default();
    if release == running {
        return Ok(());
    }
    ui::heading("Reboot required");
    ui::info(&format!(
        "Kernel {release} is installed but {running} is running."
    ));
    if ctx.ask("Would you like to reboot now?", false) {
        if !ctx.dry_run {
            countdown();
        }
        let reboot = Cmd::new("systemctl").arg("reboot");
        match ctx.exec(&reboot)? {
            Some(0) if !ctx.dry_run => out.rebooting = true,
            Some(0) => {}
            code => ui::error(&format!(
                "`{}` failed (exit code {code:?}); the reboot has been aborted.",
                reboot.display()
            )),
        }
    } else {
        ui::warn("No reboot was done. Reboot soon to start the new kernel.");
        out.reboot_reasons.push(format!(
            "kernel {release} is installed, {running} is running"
        ));
    }
    Ok(())
}

fn countdown() {
    use std::io::Write;
    for s in (1..=5).rev() {
        print!("\r    Rebooting in {s}... (Ctrl-C to cancel)");
        let _ = std::io::stdout().flush();
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    println!();
}

/// Make sure GRUB has an entry for the new kernel. installkernel normally
/// takes care of it; when it did not, grub.cfg is regenerated (no question,
/// as on Arch where the kernel hooks do this).
fn grub_step(ctx: &Ctx, release: &str) -> Result<()> {
    let grub = &ctx.paths.grub_cfg;
    let grub_s = grub.display().to_string();
    let referenced = match std::fs::read_to_string(grub) {
        Ok(text) => Some(text.contains(release)),
        // Another boot loader: nothing to check.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            match ctx.root_query(Cmd::new("grep").args(["-qF", release, &grub_s]))? {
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
    if referenced == Some(false) {
        ui::heading("Updating the boot loader");
        ui::info(&format!("{grub_s} has no entry for kernel {release}."));
        ctx.exec(&ctx.root(Cmd::new("grub-mkconfig").args(["-o", &grub_s])))?;
    }
    Ok(())
}

/// Services still running code from replaced libraries: pick which to
/// restart by number. Applications and session processes are listed, since
/// restarting them is up to the user.
pub fn services_step(ctx: &Ctx, out: &mut Outcome) -> Result<()> {
    let mut scan = services::scan(&ctx.paths.proc_root);
    let mut partial = scan.unreadable > 0;
    if scan.unreadable > 0 {
        ui::info(&format!(
            "{} process(es) belong to other users; scanning them as root.",
            scan.unreadable
        ));
        let cmd = Cmd::new(ctx.exe.clone()).arg("scan-deleted");
        match ctx.root_query(cmd) {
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
    out.reboot_reasons
        .extend(advice.reboot_reasons.iter().cloned());
    let mut restart: Vec<(String, Cmd)> = Vec::new();
    for u in &advice.system_services {
        restart.push((
            u.clone(),
            ctx.root(Cmd::new("systemctl").args(["restart", u])),
        ));
    }
    for u in &advice.user_services {
        restart.push((
            format!("{u} (your session)"),
            Cmd::new("systemctl").args(["--user", "restart", u]),
        ));
    }
    if restart.is_empty() {
        ui::done(if partial {
            "None of your own services uses replaced libraries (system processes not checked)."
        } else {
            "No service requires a restart."
        });
    } else {
        ui::heading("Services using replaced libraries");
        for (n, (label, _)) in restart.iter().enumerate() {
            println!("    {} - {label}", n + 1);
        }
        println!();
        let picked = loop {
            let answer = ctx.line(
                "Select the service(s) to restart (e.g. 1 3 5), 0 to restart them all, or press Enter to continue without restarting:",
            );
            match ui::parse_selection(&answer, restart.len()) {
                Some(p) => break p,
                None => ui::warn("Invalid input"),
            }
        };
        if picked.is_empty() {
            ui::warn(
                "No service was restarted. Restart them soon so they use the updated libraries.",
            );
        }
        for n in picked {
            let (label, cmd) = &restart[n - 1];
            if ctx.exec(cmd)? == Some(0) {
                ui::info(&format!("{label} restarted."));
            } else {
                ui::error(&format!(
                    "{label} could not be restarted; check its status."
                ));
            }
        }
    }
    if !advice.apps.is_empty() {
        ui::info(&format!(
            "Applications to restart when convenient: {}",
            advice.apps.join(", ")
        ));
    }
    if !advice.other_commands.is_empty() {
        ui::info(&format!(
            "Other programs using old files: {}",
            advice.other_commands.join(", ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::FakeRunner;

    const WORLD_PRETEND: &str = "emerge -puDN --with-bdeps=y --color=n @world";
    const WORLD: &str = "sudo emerge -avuDN --with-bdeps=y @world";
    const DEPCLEAN: &str = "emerge --pretend --depclean";
    const PORTAGEQ: &str = "portageq envvar CONFIG_PROTECT CONFIG_PROTECT_MASK";
    const PROCEED: &str = "Proceed with update?";
    const DEPCLEAN_Q: &str = "Would you like to remove them now?";
    const CACHE_Q: &str = "Would you like to remove them from the cache now?";

    struct Env {
        dir: tempfile::TempDir,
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
        Ok(Env { dir, paths })
    }

    fn runner(e: &Env, world: &str, news: &str) -> FakeRunner {
        let d = format!("{}\n", e.dir.path().display());
        FakeRunner::new()
            .respond_text("eselect news count new", news, 0)
            .respond(
                "eselect news list",
                Some("synthetic-eselect-news-list-unread.txt"),
                None,
                0,
            )
            .respond_text("eselect news read 30", "Title: Python 3.14\n", 0)
            .respond(WORLD_PRETEND, Some(world), None, 0)
            .respond(DEPCLEAN, Some("real-emerge-depclean-pretend.txt"), None, 0)
            .respond_text(PORTAGEQ, "/nonexistent-etc\n\n", 0)
            .respond_text("portageq distdir", &d, 0)
            .respond_text("portageq pkgdir", &d, 0)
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

    fn cfg() -> Config {
        Config {
            include_flatpak: false,
            run_glsa: false,
            ..Config::default()
        }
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
            exe: "/usr/bin/portup".into(),
            state_path: paths.vdb.with_file_name("state.json"),
            elevate: Elevate::Sudo,
            live: false,
        }
    }

    /// Commands that change something (everything run through sudo, plus
    /// the reboot and news reads).
    fn changing(r: &FakeRunner) -> Vec<String> {
        r.calls
            .borrow()
            .iter()
            .filter(|c| {
                c.starts_with("sudo ")
                    || c.starts_with("systemctl")
                    || c.starts_with("eselect news read")
            })
            .cloned()
            .collect()
    }

    fn io(e: std::io::Error) -> Error {
        Error::Other(e.to_string())
    }

    #[test]
    fn full_update_asks_only_arch_update_questions() -> Result<()> {
        let e = env().map_err(io)?;
        let r = runner(&e, "synthetic-emerge-upgrades.txt", "0\n");
        let cfg = cfg();
        let prompt = ScriptedPrompt::new(&[true, true, true]);
        let c = ctx(&r, &cfg, &prompt, &e.paths, false);
        let out = run(&c)?;
        assert_eq!(out.stop, None);
        assert!(out.world_ok);
        let st = State::load(&c.state_path)?;
        assert!(st.and_then(|s| s.last_world_update).is_some());
        assert_eq!(
            changing(&r),
            vec![
                WORLD,
                "sudo emerge --ask --depclean",
                "sudo eclean-dist --deep"
            ]
        );
        // One question before updating; the others only because there was
        // something to remove. No news (none unread), no extra confirmations.
        assert_eq!(*prompt.asked.borrow(), vec![PROCEED, DEPCLEAN_Q, CACHE_Q]);
        assert!(out.reboot_reasons.is_empty());
        Ok(())
    }

    #[test]
    fn dry_run_runs_nothing_privileged() -> Result<()> {
        let e = env().map_err(io)?;
        let r = runner(&e, "synthetic-emerge-upgrades.txt", "3\n");
        let cfg = cfg();
        let prompt = ScriptedPrompt::new(&[]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, true))?;
        assert_eq!(out.stop, None);
        assert_eq!(changing(&r), Vec::<String>::new());
        assert!(prompt.asked.borrow().is_empty(), "dry-run never prompts");
        // The pretend list contains a kernel upgrade.
        assert_eq!(out.reboot_reasons, vec!["a new kernel would be installed"]);
        Ok(())
    }

    #[test]
    fn declined_update_changes_nothing() -> Result<()> {
        let e = env().map_err(io)?;
        let r = runner(&e, "synthetic-emerge-upgrades.txt", "3\n");
        let cfg = cfg();
        let prompt = ScriptedPrompt::new(&[false]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        assert_eq!(out.stop, Some(Stop::Declined));
        assert_eq!(out.stop.map(Stop::exit_code), Some(4));
        assert_eq!(changing(&r), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn unread_news_is_offered_and_read_by_number() -> Result<()> {
        let e = env().map_err(io)?;
        let r = runner(&e, "synthetic-emerge-upgrades.txt", "3\n");
        let cfg = cfg();
        // Items 28-32 are listed; number 3 is item [30].
        let prompt = ScriptedPrompt::new(&[true, false, false]).with_lines(&["9", "3"]);
        run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        let changes = changing(&r);
        assert_eq!(changes[..2], ["eselect news read 30", WORLD]);
        // "9" is out of range, so the question came back.
        let asked = prompt.asked.borrow();
        assert_eq!(asked[1], asked[2]);
        assert!(asked[1].starts_with("Select the news to read"));
        Ok(())
    }

    #[test]
    fn failed_world_stops_the_update() -> Result<()> {
        let e = env().map_err(io)?;
        let r = runner(&e, "synthetic-emerge-upgrades.txt", "0\n").interactive_code(WORLD, 1);
        let cfg = cfg();
        let prompt = ScriptedPrompt::new(&[true]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        assert_eq!(out.stop, Some(Stop::Failed));
        assert!(!r.calls.borrow().iter().any(|c| c.contains("depclean")));
        Ok(())
    }

    #[test]
    fn nothing_to_update_still_tidies_up() -> Result<()> {
        let e = env().map_err(io)?;
        let r = runner(&e, "real-emerge-world-uptodate.txt", "0\n");
        let cfg = cfg();
        let prompt = ScriptedPrompt::new(&[false, false]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        assert_eq!(out.stop, None);
        assert!(!out.world_ok);
        assert_eq!(*prompt.asked.borrow(), vec![DEPCLEAN_Q, CACHE_Q]);
        assert_eq!(changing(&r), Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn preserved_libs_grub_and_reboot_offer() -> Result<()> {
        let e = env().map_err(io)?;
        std::fs::write(&e.paths.preserved_registry, r#"{"dev-libs/icu:0": []}"#).map_err(io)?;
        // A newer kernel is installed but grub.cfg only knows the old one.
        std::fs::create_dir_all(e.paths.modules.join("6.18.70-gentoo-dist-bin/kernel"))
            .map_err(io)?;
        std::fs::write(&e.paths.grub_cfg, "linux /kernel-6.18.67-gentoo-dist-bin\n").map_err(io)?;
        let r = runner(&e, "synthetic-emerge-upgrades.txt", "0\n");
        let cfg = cfg();
        // proceed: yes; depclean: no; cache: no; reboot: no.
        let prompt = ScriptedPrompt::new(&[true, false, false, false]);
        let out = run(&ctx(&r, &cfg, &prompt, &e.paths, false))?;
        let grub = format!("sudo grub-mkconfig -o {}", e.paths.grub_cfg.display());
        assert_eq!(
            changing(&r),
            vec![
                WORLD.to_string(),
                "sudo emerge @preserved-rebuild".into(),
                grub
            ]
        );
        assert_eq!(
            prompt.asked.borrow().last().map(String::as_str),
            Some("Would you like to reboot now?")
        );
        assert_eq!(
            out.reboot_reasons,
            vec!["kernel 6.18.70-gentoo-dist-bin is installed, 6.18.67-gentoo-dist-bin is running"]
        );
        Ok(())
    }

    #[test]
    fn services_are_restarted_by_number() -> Result<()> {
        let e = env().map_err(io)?;
        for (pid, unit) in [(10, "sshd.service"), (11, "cupsd.service")] {
            let d = e.paths.proc_root.join(pid.to_string());
            std::fs::create_dir_all(&d).map_err(io)?;
            std::fs::write(
                d.join("maps"),
                "7f00-7f01 r-xp 0 00:1e 1 /usr/lib64/libssl.so.3 (deleted)\n",
            )
            .map_err(io)?;
            std::fs::write(d.join("cgroup"), format!("0::/system.slice/{unit}\n")).map_err(io)?;
        }
        let r = FakeRunner::new();
        let cfg = cfg();
        let prompt = ScriptedPrompt::new(&[]).with_lines(&["2"]);
        let mut out = Outcome::default();
        services_step(&ctx(&r, &cfg, &prompt, &e.paths, false), &mut out)?;
        // Listed alphabetically: 1 cupsd, 2 sshd.
        assert_eq!(changing(&r), vec!["sudo systemctl restart sshd.service"]);
        Ok(())
    }

    #[test]
    fn second_update_warns_and_asks() -> Result<()> {
        let d = tempfile::tempdir().map_err(io)?;
        let path = d.path().join("update.lock");
        let first = lock(&path, &ScriptedPrompt::new(&[]))?;
        assert!(matches!(first, Lock::Held { .. }));
        let p = ScriptedPrompt::new(&[false]);
        assert!(matches!(lock(&path, &p)?, Lock::Declined));
        assert_eq!(*p.asked.borrow(), vec!["Proceed anyway?"]);
        assert!(matches!(
            lock(&path, &ScriptedPrompt::new(&[true]))?,
            Lock::Shared
        ));
        Ok(())
    }

    #[test]
    fn live_adds_live_rebuild() {
        let c = world_cmd(&Config::default(), true).elevate(Elevate::Doas);
        assert_eq!(
            c.display(),
            "doas emerge -avuDN --with-bdeps=y @world @live-rebuild"
        );
    }
}
