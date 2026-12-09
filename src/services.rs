//! Find processes still using deleted files (old libraries replaced by an
//! update) and work out what to restart.
//!
//! A process keeps an old library mapped until it restarts; `/proc/PID/maps`
//! then shows the path followed by "(deleted)". The cgroup of the process
//! tells which systemd unit it belongs to.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleProcess {
    pub pid: u32,
    pub command: String,
    pub owner: Owner,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "type", content = "name")]
pub enum Owner {
    /// PID 1 itself.
    Init,
    SystemService(String),
    UserService(String),
    /// A desktop application started in its own scope (app-*.scope).
    App(String),
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scan {
    pub processes: Vec<StaleProcess>,
    /// Processes whose maps could not be read (other users, root).
    pub unreadable: usize,
}

/// Paths that are not libraries or programs: shared memory, memfd, temp
/// files... Their "(deleted)" mark means nothing after an update.
fn is_relevant(path: &str) -> bool {
    const IGNORE: &[&str] = &[
        "/dev/",
        "/memfd:",
        "/tmp/",
        "/var/tmp/",
        "/run/",
        "/SYSV",
        "/home/",
        "/proc/",
    ];
    if !path.starts_with('/') || IGNORE.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    const SYSTEM: &[&str] = &[
        "/usr/lib",
        "/usr/bin",
        "/usr/sbin",
        "/usr/libexec",
        "/lib",
        "/bin",
        "/sbin",
        "/opt/",
    ];
    path.contains(".so") || SYSTEM.iter().any(|p| path.starts_with(p))
}

/// Deleted file paths in a `maps` file, without duplicates.
pub fn deleted_in_maps(maps: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for line in maps.lines() {
        let Some(rest) = line.strip_suffix(" (deleted)") else {
            continue;
        };
        // address perms offset dev inode pathname: skip five fields; the
        // path itself may contain spaces.
        let mut path = rest;
        for _ in 0..5 {
            path = path.trim_start();
            path = path.find(char::is_whitespace).map_or("", |i| &path[i..]);
        }
        let path = path.trim();
        if is_relevant(path) {
            set.insert(path.to_string());
        }
    }
    set.into_iter().collect()
}

/// Map the cgroup v2 path of a process to its owner.
pub fn owner_from_cgroup(pid: u32, cgroup: &str) -> Owner {
    if pid == 1 {
        return Owner::Init;
    }
    let path = cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap_or("")
        .trim();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let in_user_manager = parts.iter().any(|p| p.starts_with("user@"));
    // Deepest unit wins: "user@1000.service/app.slice/foo.service" -> foo.
    let unit = parts
        .iter()
        .rev()
        .find(|p| p.ends_with(".service") || p.ends_with(".scope"))
        .copied();
    let manager = parts.iter().find(|p| p.starts_with("user@")).copied();
    match unit {
        // The user's own systemd instance.
        Some("init.scope") if in_user_manager => {
            Owner::UserService(manager.unwrap_or("user@.service").to_string())
        }
        Some(u) if in_user_manager && u.ends_with(".scope") => Owner::App(app_name(u)),
        Some(u) if in_user_manager && u.starts_with("user@") => Owner::Unknown,
        Some(u) if in_user_manager => Owner::UserService(u.to_string()),
        Some(u) if u.ends_with(".service") => Owner::SystemService(u.to_string()),
        _ => Owner::Unknown,
    }
}

/// "app-org.kde.konsole@a1b2.scope" -> "org.kde.konsole"
fn app_name(scope: &str) -> String {
    let s = scope.trim_end_matches(".scope");
    let s = s.strip_prefix("app-").unwrap_or(s);
    let s = s.split('@').next().unwrap_or(s);
    // Some launchers add "-<pid>" or "-<random>" at the end.
    match s.rsplit_once('-') {
        Some((head, tail))
            if tail.chars().all(|c| c.is_ascii_alphanumeric()) && tail.len() >= 6 =>
        {
            head.to_string()
        }
        _ => s.to_string(),
    }
}

pub fn scan(proc_root: &Path) -> Scan {
    let mut out = Scan::default();
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return out;
    };
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let dir = e.path();
        let maps = match std::fs::read_to_string(dir.join("maps")) {
            Ok(m) => m,
            Err(_) => {
                out.unreadable += 1;
                continue;
            }
        };
        let files = deleted_in_maps(&maps);
        if files.is_empty() {
            continue;
        }
        let command = std::fs::read_to_string(dir.join("comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let cgroup = std::fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
        out.processes.push(StaleProcess {
            pid,
            command,
            owner: owner_from_cgroup(pid, &cgroup),
            files,
        });
    }
    out.processes.sort_by_key(|p| p.pid);
    out
}

/// What to tell the user.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Advice {
    pub system_services: Vec<String>,
    pub user_services: Vec<String>,
    pub apps: Vec<String>,
    pub other_commands: Vec<String>,
    /// Restarting these would end the session; a reboot is simpler.
    pub reboot_reasons: Vec<String>,
}

/// Units whose restart kills the graphical session or the bus.
fn is_session_critical(unit: &str) -> bool {
    const CRITICAL: &[&str] = &[
        "dbus.service",
        "dbus-broker.service",
        "systemd-logind.service",
        "display-manager.service",
        "sddm.service",
        "plasma-kwin_wayland.service",
        "plasma-plasmashell.service",
        "plasma-ksmserver.service",
        "user@",
    ];
    CRITICAL.iter().any(|c| unit.starts_with(c))
}

pub fn advise(scan: &Scan) -> Advice {
    let mut a = Advice::default();
    let mut sys = BTreeSet::new();
    let mut user = BTreeSet::new();
    let mut apps = BTreeSet::new();
    let mut other = BTreeSet::new();
    let mut reboot = BTreeSet::new();
    for p in &scan.processes {
        match &p.owner {
            Owner::Init => {
                reboot.insert("systemd (PID 1) uses replaced libraries; `sudo systemctl daemon-reexec` also works".to_string());
            }
            Owner::SystemService(u) | Owner::UserService(u) if is_session_critical(u) => {
                reboot.insert(format!("{u} uses replaced libraries"));
            }
            Owner::SystemService(u) => {
                sys.insert(u.clone());
            }
            Owner::UserService(u) => {
                user.insert(u.clone());
            }
            Owner::App(name) => {
                apps.insert(name.clone());
            }
            Owner::Unknown => {
                other.insert(p.command.clone());
            }
        }
    }
    a.system_services = sys.into_iter().collect();
    a.user_services = user.into_iter().collect();
    a.apps = apps.into_iter().collect();
    a.other_commands = other.into_iter().collect();
    a.reboot_reasons = reboot.into_iter().collect();
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = "\
7f00-7f01 r--p 00000000 00:1e 1234   /usr/lib64/libssl.so.3.5.3 (deleted)
7f01-7f02 r-xp 00001000 00:1e 1234   /usr/lib64/libssl.so.3.5.3 (deleted)
7f02-7f03 rw-s 00000000 00:01 99     /memfd:wayland-cursor (deleted)
7f03-7f04 rw-s 00000000 00:05 98     /dev/shm/.org.chromium.x (deleted)
7f04-7f05 r--p 00000000 00:1e 77     /usr/lib64/libc.so.6
7f05-7f06 r--p 00000000 00:1e 78     /usr/share/fonts/a font.ttf (deleted)
7f06-7f07 r--p 00000000 00:1e 79     /usr/lib64/qt6/plugins/my plugin.so (deleted)
";

    #[test]
    fn only_replaced_program_files() {
        assert_eq!(
            deleted_in_maps(MAPS),
            vec![
                "/usr/lib64/libssl.so.3.5.3".to_string(),
                "/usr/lib64/qt6/plugins/my plugin.so".to_string()
            ]
        );
    }

    #[test]
    fn cgroups_to_owners() {
        assert_eq!(owner_from_cgroup(1, "0::/init.scope\n"), Owner::Init);
        assert_eq!(
            owner_from_cgroup(5, "0::/system.slice/sshd.service\n"),
            Owner::SystemService("sshd.service".into())
        );
        assert_eq!(
            owner_from_cgroup(
                6,
                "0::/user.slice/user-1000.slice/user@1000.service/session.slice/plasma-kwin_wayland.service\n"
            ),
            Owner::UserService("plasma-kwin_wayland.service".into())
        );
        assert_eq!(
            owner_from_cgroup(
                7,
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole@4b6f2f8e.scope\n"
            ),
            Owner::App("org.kde.konsole".into())
        );
        assert_eq!(
            owner_from_cgroup(
                8,
                "0::/user.slice/user-1000.slice/user@1000.service/init.scope\n"
            ),
            Owner::UserService("user@1000.service".into())
        );
        assert_eq!(owner_from_cgroup(9, ""), Owner::Unknown);
    }

    #[test]
    fn advice_groups_and_flags_session_units() {
        let p = |pid, owner| StaleProcess {
            pid,
            command: format!("c{pid}"),
            owner,
            files: vec![],
        };
        let scan = Scan {
            processes: vec![
                p(1, Owner::Init),
                p(2, Owner::SystemService("sshd.service".into())),
                p(3, Owner::SystemService("dbus-broker.service".into())),
                p(4, Owner::UserService("pipewire.service".into())),
                p(5, Owner::App("firefox".into())),
                p(6, Owner::Unknown),
            ],
            unreadable: 0,
        };
        let a = advise(&scan);
        assert_eq!(a.system_services, vec!["sshd.service"]);
        assert_eq!(a.user_services, vec!["pipewire.service"]);
        assert_eq!(a.apps, vec!["firefox"]);
        assert_eq!(a.other_commands, vec!["c6"]);
        assert_eq!(a.reboot_reasons.len(), 2);
    }

    #[test]
    fn scan_fake_proc() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let p = d.path().join("42");
        std::fs::create_dir(&p)?;
        std::fs::write(p.join("maps"), MAPS)?;
        std::fs::write(p.join("comm"), "sshd\n")?;
        std::fs::write(p.join("cgroup"), "0::/system.slice/sshd.service\n")?;
        std::fs::create_dir(d.path().join("43"))?; // no maps: unreadable
        std::fs::create_dir(d.path().join("self"))?; // not a pid
        let s = scan(d.path());
        assert_eq!(s.unreadable, 1);
        assert_eq!(s.processes.len(), 1);
        assert_eq!(s.processes[0].command, "sshd");
        Ok(())
    }
}
