//! Read-only facts about the installed system: the package database, the
//! kernels, the boot loader config. Paths are injectable for tests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::emerge::split_cpv;

#[derive(Debug, Clone)]
pub struct SysPaths {
    /// Installed package database.
    pub vdb: PathBuf,
    pub modules: PathBuf,
    pub proc_root: PathBuf,
    pub grub_cfg: PathBuf,
    pub preserved_registry: PathBuf,
    pub osrelease: PathBuf,
    /// The ::gentoo repository's sync timestamp.
    pub sync_timestamp: PathBuf,
}

impl Default for SysPaths {
    fn default() -> Self {
        SysPaths {
            vdb: "/var/db/pkg".into(),
            modules: "/lib/modules".into(),
            proc_root: "/proc".into(),
            grub_cfg: "/boot/grub/grub.cfg".into(),
            preserved_registry: "/var/lib/portage/preserved_libs_registry".into(),
            osrelease: "/proc/sys/kernel/osrelease".into(),
            sync_timestamp: "/var/db/repos/gentoo/metadata/timestamp.chk".into(),
        }
    }
}

/// Installed packages: "cat/pn" -> versions.
pub type Snapshot = BTreeMap<String, BTreeSet<String>>;

pub fn snapshot(vdb: &Path) -> Snapshot {
    let mut snap = Snapshot::new();
    let Ok(cats) = std::fs::read_dir(vdb) else {
        return snap;
    };
    for cat in cats.flatten() {
        let cat_name = cat.file_name().to_string_lossy().into_owned();
        let Ok(pkgs) = std::fs::read_dir(cat.path()) else {
            continue;
        };
        for pkg in pkgs.flatten() {
            let pf = pkg.file_name().to_string_lossy().into_owned();
            // Portage leaves "-MERGING-" directories during a merge.
            if pf.starts_with("-MERGING-") {
                continue;
            }
            let cpv = format!("{cat_name}/{pf}");
            if let Some((cp, ver)) = split_cpv(&cpv) {
                snap.entry(cp.to_string())
                    .or_default()
                    .insert(ver.to_string());
            }
        }
    }
    snap
}

/// Packages whose installed versions differ between two snapshots
/// (installed, removed, upgraded or downgraded). Rebuilds of the same
/// version are not visible here.
pub fn changed(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let empty = BTreeSet::new();
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    keys.into_iter()
        .filter(|k| before.get(*k).unwrap_or(&empty) != after.get(*k).unwrap_or(&empty))
        .cloned()
        .collect()
}

pub fn is_kernel_package(cp: &str) -> bool {
    let Some(pn) = cp.strip_prefix("sys-kernel/") else {
        return false;
    };
    pn.starts_with("gentoo-kernel") || pn == "vanilla-kernel" || pn.ends_with("-sources")
}

/// A package that builds kernel modules (inherits linux-mod-r1 or the old
/// linux-mod eclass), judged from its INHERITED file.
pub fn builds_modules(vdb: &Path, cp: &str, snap: &Snapshot) -> bool {
    let Some(versions) = snap.get(cp) else {
        return false;
    };
    let Some((cat, pn)) = cp.split_once('/') else {
        return false;
    };
    versions.iter().any(|v| {
        std::fs::read_to_string(vdb.join(cat).join(format!("{pn}-{v}")).join("INHERITED"))
            .is_ok_and(|s| s.split_whitespace().any(|e| e.starts_with("linux-mod")))
    })
}

pub fn running_kernel(osrelease: &Path) -> Option<String> {
    std::fs::read_to_string(osrelease)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Compare kernel release strings by their numeric parts:
/// "6.18.70-gentoo-dist" > "6.18.9-gentoo-dist".
fn release_key(r: &str) -> Vec<u64> {
    r.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap_or(0))
        .collect()
}

/// Highest kernel release that has a modules directory.
pub fn newest_installed_kernel(modules: &Path) -> Option<String> {
    std::fs::read_dir(modules)
        .ok()?
        .flatten()
        .filter(|e| e.path().join("modules.dep").exists() || e.path().join("kernel").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .max_by(|a, b| release_key(a).cmp(&release_key(b)).then_with(|| a.cmp(b)))
}

/// `Some(newest)` when a newer kernel than the running one is installed.
pub fn reboot_for_kernel(paths: &SysPaths) -> Option<String> {
    let running = running_kernel(&paths.osrelease)?;
    let newest = newest_installed_kernel(&paths.modules)?;
    (release_key(&newest) > release_key(&running)).then_some(newest)
}

/// The registry is a JSON object keyed by package; "{}" means empty.
pub fn registry_has_entries(text: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(m)) => !m.is_empty(),
        // Not JSON (very old Portage used pickle): assume something is there
        // if the file is not trivially empty.
        _ => text.trim().len() > 2,
    }
}

/// Size of a directory tree in bytes, ignoring unreadable parts.
pub fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    total
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Most recent modification time of an installed package entry: when
/// something was last merged.
pub fn last_merge_time(vdb: &Path) -> Option<i64> {
    let mut newest = None;
    for cat in std::fs::read_dir(vdb).ok()?.flatten() {
        let Ok(pkgs) = std::fs::read_dir(cat.path()) else {
            continue;
        };
        for p in pkgs.flatten() {
            if let Some(t) = mtime_secs(&p.path().join("COUNTER")) {
                newest = newest.max(Some(t));
            }
        }
    }
    newest
}

/// Effective user id, from /proc/self/status ("Uid: real effective ...").
pub fn effective_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|u| u.parse().ok())
}

pub fn mtime_secs(path: &Path) -> Option<i64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    let d = m.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(d.as_secs()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(vdb: &Path, cpv: &str, inherited: &str) -> std::io::Result<()> {
        let d = vdb.join(cpv);
        std::fs::create_dir_all(&d)?;
        std::fs::write(d.join("INHERITED"), inherited)
    }

    #[test]
    fn snapshot_diff_and_modules() -> std::io::Result<()> {
        let t = tempfile::tempdir()?;
        let vdb = t.path();
        mk(
            vdb,
            "sys-kernel/gentoo-kernel-bin-6.18.67",
            "dist-kernel-utils",
        )?;
        mk(vdb, "app-misc/jq-1.8.1", "")?;
        mk(
            vdb,
            "x11-drivers/nvidia-drivers-580.1",
            "linux-mod-r1 toolchain-funcs",
        )?;
        let before = snapshot(vdb);
        assert_eq!(before.len(), 3);

        std::fs::remove_dir_all(vdb.join("app-misc/jq-1.8.1"))?;
        mk(vdb, "app-misc/jq-1.8.2", "")?;
        mk(vdb, "sys-kernel/gentoo-kernel-bin-6.18.70", "")?;
        std::fs::create_dir_all(vdb.join("dev-libs/-MERGING-foo-1"))?;
        let after = snapshot(vdb);
        let ch = changed(&before, &after);
        assert_eq!(ch, vec!["app-misc/jq", "sys-kernel/gentoo-kernel-bin"]);
        assert!(ch.iter().any(|c| is_kernel_package(c)));
        assert!(builds_modules(vdb, "x11-drivers/nvidia-drivers", &after));
        assert!(!builds_modules(vdb, "app-misc/jq", &after));
        Ok(())
    }

    #[test]
    fn kernel_names() {
        assert!(is_kernel_package("sys-kernel/gentoo-kernel"));
        assert!(is_kernel_package("sys-kernel/gentoo-kernel-bin"));
        assert!(is_kernel_package("sys-kernel/gentoo-sources"));
        assert!(!is_kernel_package("sys-kernel/linux-firmware"));
        assert!(!is_kernel_package("sys-kernel/dracut"));
    }

    #[test]
    fn newer_kernel_means_reboot() -> std::io::Result<()> {
        let t = tempfile::tempdir()?;
        let modules = t.path().join("modules");
        for r in ["6.18.9-gentoo-dist-bin", "6.18.67-gentoo-dist-bin"] {
            std::fs::create_dir_all(modules.join(r).join("kernel"))?;
        }
        std::fs::create_dir_all(modules.join("6.99.0-leftover"))?; // no modules
        let os = t.path().join("osrelease");
        std::fs::write(&os, "6.18.9-gentoo-dist-bin\n")?;
        let paths = SysPaths {
            modules,
            osrelease: os.clone(),
            ..SysPaths::default()
        };
        assert_eq!(
            reboot_for_kernel(&paths).as_deref(),
            Some("6.18.67-gentoo-dist-bin")
        );
        std::fs::write(&os, "6.18.67-gentoo-dist-bin\n")?;
        assert_eq!(reboot_for_kernel(&paths), None);
        Ok(())
    }

    #[test]
    fn registry() {
        assert!(!registry_has_entries("{}"));
        assert!(!registry_has_entries("{}\n"));
        assert!(registry_has_entries(
            r#"{"dev-libs/icu:0": ["dev-libs/icu-77.1", "1", ["/usr/lib64/libicuuc.so.77"]]}"#
        ));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
