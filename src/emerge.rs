//! Parser for `emerge --pretend` output.
//!
//! Only the text emerge prints is used; nothing here runs a command. The
//! parser is tolerant: lines it does not understand are skipped, and
//! problems emerge reports (blockers, masked packages, required USE or
//! keyword changes, circular dependencies...) become [`Attention`] items
//! instead of errors, so `check` can still show what it found.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// A newer version of an installed package (including a new slot that
    /// replaces an older version, e.g. a kernel).
    Upgrade,
    /// A package that is not installed yet (a new dependency).
    New,
    /// Same version, rebuilt (USE change, sub-slot change...).
    Rebuild,
    Downgrade,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PackageChange {
    pub kind: ChangeKind,
    /// `category/name`
    pub package: String,
    pub new_version: String,
    pub old_version: Option<String>,
    pub slot: Option<String>,
    pub repo: Option<String>,
    /// Upstream prebuilt package (`-bin` suffix), installed without compiling.
    pub is_bin: bool,
    /// Installed from a Portage binary package (`[binary ...]`).
    pub from_binpkg: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttentionKind {
    Blocker,
    SlotConflict,
    Masked,
    KeywordChange,
    UseChange,
    LicenseChange,
    CircularDependency,
    UnsatisfiedDependency,
    Other,
}

impl AttentionKind {
    pub fn label(self) -> &'static str {
        match self {
            AttentionKind::Blocker => "blocker",
            AttentionKind::SlotConflict => "slot conflict",
            AttentionKind::Masked => "masked package",
            AttentionKind::KeywordChange => "keyword change needed",
            AttentionKind::UseChange => "USE change needed",
            AttentionKind::LicenseChange => "license change needed",
            AttentionKind::CircularDependency => "circular dependency",
            AttentionKind::UnsatisfiedDependency => "unsatisfied dependency",
            AttentionKind::Other => "emerge error",
        }
    }
}

/// Something emerge reported that a human must sort out.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Attention {
    pub kind: AttentionKind,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub packages: Vec<PackageChange>,
    pub attention: Vec<Attention>,
}

/// Parse the combined stdout+stderr of `emerge --pretend`.
///
/// `exit_code` is used only to make sure a failed run that printed nothing
/// we recognise is still reported.
pub fn parse_pretend(text: &str, exit_code: Option<i32>) -> Plan {
    let text = strip_ansi(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut plan = Plan::default();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some(entry) = parse_bracket_line(line) {
            match entry {
                Entry::Package(p) => plan.packages.push(p),
                Entry::HardBlocker(detail) => plan.attention.push(Attention {
                    kind: AttentionKind::Blocker,
                    detail,
                }),
                Entry::Ignored => {}
            }
        } else if line.starts_with("!!! Multiple package instances within a single package slot") {
            // The conflicting slot is the first line that is not part of the
            // "!!!" banner, e.g. "dev-libs/icu:0".
            let detail = lines[i + 1..]
                .iter()
                .map(|l| l.trim())
                .find(|l| !l.is_empty() && !l.starts_with("!!!"))
                .unwrap_or("unknown package")
                .to_string();
            plan.attention.push(Attention {
                kind: AttentionKind::SlotConflict,
                detail,
            });
        } else if let Some(kind) = autounmask_header(line) {
            // A block of "# required by" comments followed by the atoms to
            // add to package.use / package.accept_keywords / ...
            let mut j = i + 1;
            while j < lines.len() && !lines[j].trim().is_empty() {
                let l = lines[j].trim();
                if !l.starts_with('#') && !l.starts_with('(') {
                    plan.attention.push(Attention {
                        kind,
                        detail: l.to_string(),
                    });
                }
                j += 1;
            }
            i = j;
            continue;
        } else if line.starts_with("!!! All ebuilds that could satisfy") {
            let atom = quoted(line).unwrap_or("?");
            let mut reasons = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j].trim();
                if let Some(r) = l.strip_prefix("- ") {
                    reasons.push(r.to_string());
                } else if !l.starts_with("!!!") && !l.is_empty() {
                    break;
                }
                j += 1;
            }
            let detail = if reasons.is_empty() {
                format!("{atom}: all versions are masked")
            } else {
                reasons.join("; ")
            };
            plan.attention.push(Attention {
                kind: AttentionKind::Masked,
                detail,
            });
            i = j;
            continue;
        } else if line.contains("Error: circular dependencies") {
            let mut detail = lines[i + 1..]
                .iter()
                .map(|l| l.trim())
                .find(|l| l.starts_with('('))
                .map(|l| first_paren(l).unwrap_or(l).to_string())
                .unwrap_or_else(|| "see emerge output".into());
            // emerge often suggests a USE change that breaks the cycle.
            if let Some(hint) = lines[i + 1..]
                .iter()
                .map(|l| l.trim())
                .find(|l| l.starts_with("- ") && l.contains("Change USE"))
            {
                detail = format!("{detail}; suggested: {}", &hint[2..]);
            }
            plan.attention.push(Attention {
                kind: AttentionKind::CircularDependency,
                detail,
            });
        } else if line.starts_with("emerge: there are no ebuilds to satisfy") {
            let atom = quoted(line).unwrap_or("?");
            let by = lines
                .get(i + 1)
                .and_then(|l| l.trim().strip_prefix("(dependency required by "))
                .and_then(quoted);
            let detail = match by {
                Some(parent) => format!("no ebuild for {atom} (required by {parent})"),
                None => format!("no ebuild for {atom}"),
            };
            plan.attention.push(Attention {
                kind: AttentionKind::UnsatisfiedDependency,
                detail,
            });
        } else if line.starts_with("!!! The ebuild selected to satisfy") {
            let atom = quoted(line).unwrap_or("?");
            let constraint = lines[i + 1..]
                .iter()
                .map(|l| l.trim())
                .skip_while(|l| !l.starts_with("The following REQUIRED_USE"))
                .nth(1)
                .filter(|l| !l.is_empty());
            let detail = match constraint {
                Some(c) => format!("{atom}: REQUIRED_USE not met: {c}"),
                None => format!("{atom} has unmet requirements"),
            };
            plan.attention.push(Attention {
                kind: AttentionKind::UnsatisfiedDependency,
                detail,
            });
        }
        i += 1;
    }

    if exit_code != Some(0) && plan.attention.is_empty() {
        let last = lines
            .iter()
            .rev()
            .map(|l| l.trim())
            .find(|l| l.starts_with("!!!") || l.starts_with("* ERROR") || l.starts_with("emerge:"))
            .unwrap_or("no details printed");
        let code = exit_code.map_or("a signal".to_string(), |c| format!("exit code {c}"));
        plan.attention.push(Attention {
            kind: AttentionKind::Other,
            detail: format!("emerge stopped with {code}: {last}"),
        });
    }
    plan
}

fn autounmask_header(line: &str) -> Option<AttentionKind> {
    let rest = line.strip_prefix("The following ")?;
    if !rest.ends_with("changes are necessary to proceed:") {
        return None;
    }
    Some(if rest.starts_with("USE") {
        AttentionKind::UseChange
    } else if rest.starts_with("keyword") {
        AttentionKind::KeywordChange
    } else if rest.starts_with("license") {
        AttentionKind::LicenseChange
    } else if rest.starts_with("mask") {
        AttentionKind::Masked
    } else {
        AttentionKind::Other
    })
}

enum Entry {
    Package(PackageChange),
    HardBlocker(String),
    Ignored,
}

/// Parse a `[ebuild  flags ] atom [old] ...` line.
fn parse_bracket_line(line: &str) -> Option<Entry> {
    let inner_end = line.find(']')?;
    let inner = line.strip_prefix('[')?.get(..inner_end - 1)?;
    let mut words = inner.split_whitespace();
    let kind_word = words.next()?;
    let flags: String = words.collect();
    let rest = line[inner_end + 1..].trim();

    match kind_word {
        "ebuild" | "binary" => {}
        "blocks" => {
            // Upper-case B: emerge cannot resolve it by itself. Lower-case
            // b is resolved automatically and only informational.
            return Some(if flags.contains('B') {
                Entry::HardBlocker(rest.to_string())
            } else {
                Entry::Ignored
            });
        }
        // nomerge (--tree), uninstall (blocker resolution)...
        "nomerge" | "uninstall" => return Some(Entry::Ignored),
        _ => return None,
    }

    let mut tokens = rest.split_whitespace();
    let atom = tokens.next()?;
    let (cpv, slot, repo) = split_atom(atom);
    let (package, version) = split_cpv(cpv)?;

    // Previously installed version(s): "[3.5.3:0/3::gentoo]" or, when
    // several are installed, "[1.0, 1.1]". Take the first.
    let old_version = match tokens.next() {
        Some(t) if t.starts_with('[') => {
            let first = t.trim_start_matches('[').trim_end_matches([']', ',']);
            let (v, _, _) = split_atom(first);
            Some(v.to_string())
        }
        _ => None,
    };

    let kind = if flags.contains('D') {
        ChangeKind::Downgrade
    } else if flags.contains('U') {
        ChangeKind::Upgrade
    } else if flags.contains('R') {
        ChangeKind::Rebuild
    } else if flags.contains('N') && old_version.is_some() {
        // "NS" with an installed version: new slot superseding an old one.
        ChangeKind::Upgrade
    } else if flags.contains('N') {
        ChangeKind::New
    } else {
        // Unknown flag set; treat it as a rebuild rather than drop it.
        ChangeKind::Rebuild
    };

    Some(Entry::Package(PackageChange {
        kind,
        is_bin: package.ends_with("-bin"),
        package: package.to_string(),
        new_version: version.to_string(),
        old_version,
        slot: slot.map(str::to_string),
        repo: repo.map(str::to_string),
        from_binpkg: kind_word == "binary",
    }))
}

/// "cat/pn-1.0:slot/sub::repo" -> ("cat/pn-1.0", Some("slot/sub"), Some("repo"))
fn split_atom(atom: &str) -> (&str, Option<&str>, Option<&str>) {
    let (rest, repo) = match atom.split_once("::") {
        Some((a, r)) => (a, Some(r)),
        None => (atom, None),
    };
    match rest.split_once(':') {
        Some((cpv, slot)) => (cpv, Some(slot), repo),
        None => (rest, None, repo),
    }
}

/// Split "cat/pn-ver" at the first hyphen that starts a valid version.
pub fn split_cpv(cpv: &str) -> Option<(&str, &str)> {
    let slash = cpv.find('/')?;
    let bytes = cpv.as_bytes();
    for (idx, b) in cpv.char_indices().skip(slash + 1) {
        if b == '-' && bytes.get(idx + 1).is_some_and(u8::is_ascii_digit) {
            let ver = &cpv[idx + 1..];
            if is_version(ver) {
                return Some((&cpv[..idx], ver));
            }
        }
    }
    None
}

/// PMS version syntax: 1.2.3[a-z]?(_suffix[N])*(-rN)?
fn is_version(v: &str) -> bool {
    let (main, rev) = match v.rsplit_once("-r") {
        Some((m, r)) if !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()) => (m, Some(r)),
        _ => (v, None),
    };
    let _ = rev;
    let mut parts = main.split('_');
    let Some(numbers) = parts.next() else {
        return false;
    };
    let numbers = numbers
        .strip_suffix(|c: char| c.is_ascii_lowercase())
        .unwrap_or(numbers);
    if numbers.is_empty()
        || !numbers
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    parts.all(|suffix| {
        ["alpha", "beta", "pre", "rc", "p"].iter().any(|s| {
            suffix
                .strip_prefix(s)
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

fn quoted(s: &str) -> Option<&str> {
    let start = s.find('"')? + 1;
    let len = s[start..].find('"')?;
    Some(&s[start..start + len])
}

/// "(dev-python/x-1:0/0::gentoo, ebuild scheduled for merge) depends on" -> "dev-python/x-1:0/0::gentoo"
fn first_paren(s: &str) -> Option<&str> {
    let inner = s.strip_prefix('(')?;
    let end = inner.find([',', ')'])?;
    Some(&inner[..end])
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// "Number to remove:     8" from `emerge --pretend --depclean`.
pub fn depclean_count(text: &str) -> Option<usize> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("Number to remove:"))
        .and_then(|n| n.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::fixture;

    fn kinds(plan: &Plan) -> Vec<AttentionKind> {
        plan.attention.iter().map(|a| a.kind).collect()
    }

    fn pkg<'a>(plan: &'a Plan, name: &str) -> &'a PackageChange {
        match plan.packages.iter().find(|p| p.package == name) {
            Some(p) => p,
            None => panic!("{name} not in plan: {:?}", plan.packages),
        }
    }

    // ---- real output captured on the target machine ----

    #[test]
    fn real_up_to_date_world_is_empty() {
        let plan = parse_pretend(&fixture("real-emerge-world-uptodate.txt"), Some(0));
        assert_eq!(plan, Plan::default());
    }

    #[test]
    fn real_new_and_rebuild_lines() {
        let plan = parse_pretend(&fixture("real-emerge-rebuild-new.txt"), Some(0));
        assert_eq!(plan.packages.len(), 4);
        assert!(plan.attention.is_empty());
        let jq = pkg(&plan, "app-misc/jq");
        assert_eq!(jq.kind, ChangeKind::New);
        assert_eq!(jq.new_version, "1.8.2");
        assert_eq!(jq.old_version, None);
        let k = pkg(&plan, "sys-kernel/gentoo-kernel-bin");
        assert_eq!(k.kind, ChangeKind::Rebuild);
        assert_eq!(k.new_version, "6.18.67");
        assert!(k.is_bin);
        assert!(!pkg(&plan, "sys-apps/less").is_bin);
    }

    #[test]
    fn real_verbose_lines_with_repo_and_use() {
        let plan = parse_pretend(&fixture("real-emerge-verbose.txt"), Some(0));
        assert_eq!(plan.packages.len(), 3);
        let n = pkg(&plan, "app-misc/neofetch");
        assert_eq!(n.kind, ChangeKind::New);
        assert_eq!(n.new_version, "7.1.0-r1");
        assert_eq!(n.repo.as_deref(), Some("gentoo"));
        assert_eq!(pkg(&plan, "app-misc/fastfetch").new_version, "2.70.0");
    }

    #[test]
    fn real_downgrade_both_formats() {
        for (f, repo) in [
            ("real-emerge-downgrade.txt", None),
            ("real-emerge-downgrade-verbose.txt", Some("gentoo")),
        ] {
            let plan = parse_pretend(&fixture(f), Some(0));
            let less = pkg(&plan, "sys-apps/less");
            assert_eq!(less.kind, ChangeKind::Downgrade, "{f}");
            assert_eq!(less.new_version, "704");
            assert_eq!(less.old_version.as_deref(), Some("710"));
            assert_eq!(less.repo.as_deref(), repo);
        }
    }

    #[test]
    fn real_masked_package() {
        let plan = parse_pretend(&fixture("real-emerge-masked.txt"), Some(1));
        assert!(plan.packages.is_empty());
        assert_eq!(kinds(&plan), vec![AttentionKind::Masked]);
        assert_eq!(
            plan.attention[0].detail,
            "sys-apps/less-9999::gentoo (masked by: missing keyword)"
        );
    }

    #[test]
    fn real_depclean_count() {
        assert_eq!(
            depclean_count(&fixture("real-emerge-depclean-pretend.txt")),
            Some(8)
        );
    }

    // ---- hand-written cases ----

    #[test]
    fn upgrades_slots_binaries_and_counts() {
        let plan = parse_pretend(&fixture("synthetic-emerge-upgrades.txt"), Some(0));
        assert_eq!(plan.packages.len(), 9);
        assert!(plan.attention.is_empty());

        let ssl = pkg(&plan, "dev-libs/openssl");
        assert_eq!(ssl.kind, ChangeKind::Upgrade);
        assert_eq!(ssl.old_version.as_deref(), Some("3.5.3"));
        assert_eq!(ssl.slot.as_deref(), Some("0/3"));

        let kernel = pkg(&plan, "sys-kernel/gentoo-kernel-bin");
        assert_eq!(kernel.kind, ChangeKind::Upgrade, "NS with old version");
        assert_eq!(kernel.new_version, "6.18.70");
        assert_eq!(kernel.old_version.as_deref(), Some("6.18.67"));
        assert!(kernel.is_bin);

        assert_eq!(
            pkg(&plan, "dev-python/trove-classifiers").kind,
            ChangeKind::New
        );
        assert_eq!(pkg(&plan, "kde-plasma/kwin").kind, ChangeKind::Rebuild);

        let code = pkg(&plan, "app-editors/vscode");
        assert!(code.from_binpkg);
        assert!(!code.is_bin);

        let ff = pkg(&plan, "www-client/firefox-bin");
        assert!(ff.is_bin);
        assert_eq!(ff.slot.as_deref(), Some("rapid"));

        assert_eq!(
            pkg(&plan, "media-libs/libplacebo").kind,
            ChangeKind::Downgrade
        );
        // A digit-leading part of the name must not be taken as the version.
        let font = pkg(&plan, "x11-fonts/font-adobe-100dpi");
        assert_eq!(font.new_version, "1.0.4-r1");
        assert_eq!(
            pkg(&plan, "dev-lang/python").new_version,
            "3.13.11_p1",
            "suffix versions"
        );
    }

    #[test]
    fn hard_blocker_needs_attention_soft_does_not() {
        let plan = parse_pretend(&fixture("synthetic-emerge-blocker.txt"), Some(1));
        assert_eq!(
            plan.packages.len(),
            2,
            "uninstall/blocks lines are not packages"
        );
        assert_eq!(kinds(&plan), vec![AttentionKind::Blocker]);
        assert!(plan.attention[0].detail.starts_with("sys-apps/oldtool"));
    }

    #[test]
    fn slot_conflict() {
        let plan = parse_pretend(&fixture("synthetic-emerge-slot-conflict.txt"), Some(1));
        assert_eq!(kinds(&plan), vec![AttentionKind::SlotConflict]);
        assert_eq!(plan.attention[0].detail, "dev-libs/icu:0");
    }

    #[test]
    fn use_keyword_and_license_changes() {
        let plan = parse_pretend(&fixture("synthetic-emerge-use-change.txt"), Some(1));
        assert_eq!(plan.packages.len(), 2, "packages are still listed");
        assert_eq!(
            kinds(&plan),
            vec![
                AttentionKind::UseChange,
                AttentionKind::KeywordChange,
                AttentionKind::LicenseChange
            ]
        );
        assert_eq!(
            plan.attention[0].detail,
            ">=media-libs/libvpx-1.15.2 postproc"
        );
        assert_eq!(plan.attention[1].detail, "=app-misc/foo-2.0 ~amd64");
    }

    #[test]
    fn circular_dependency() {
        let plan = parse_pretend(&fixture("synthetic-emerge-circular.txt"), Some(1));
        assert_eq!(kinds(&plan), vec![AttentionKind::CircularDependency]);
        assert_eq!(
            plan.attention[0].detail,
            "dev-python/setuptools-80.9.0:0/0::gentoo; suggested: dev-python/wheel-0.45.1 (Change USE: -test)"
        );
    }

    #[test]
    fn unsatisfied_and_required_use() {
        let plan = parse_pretend(&fixture("synthetic-emerge-unsatisfied.txt"), Some(1));
        assert_eq!(kinds(&plan), vec![AttentionKind::UnsatisfiedDependency]);
        assert_eq!(
            plan.attention[0].detail,
            "no ebuild for dev-libs/removed-lib (required by app-misc/foo-1.0::local)"
        );
        let plan = parse_pretend(&fixture("synthetic-emerge-required-use.txt"), Some(1));
        assert_eq!(
            plan.attention[0].detail,
            "media-libs/mesa: REQUIRED_USE not met: video_cards_radeonsi? ( llvm )"
        );
    }

    #[test]
    fn unknown_failure_is_reported_not_lost() {
        let plan = parse_pretend("weird\n!!! something broke\n", Some(2));
        assert_eq!(kinds(&plan), vec![AttentionKind::Other]);
        assert_eq!(
            plan.attention[0].detail,
            "emerge stopped with exit code 2: !!! something broke"
        );
    }

    #[test]
    fn empty_output_success() {
        assert_eq!(parse_pretend("", Some(0)), Plan::default());
    }

    #[test]
    fn colour_codes_are_ignored() {
        let line = "\u{1b}[32m[ebuild     U  ]\u{1b}[0m \u{1b}[1mdev-libs/a-2\u{1b}[0m [1]";
        let plan = parse_pretend(line, Some(0));
        assert_eq!(plan.packages[0].package, "dev-libs/a");
        assert_eq!(plan.packages[0].old_version.as_deref(), Some("1"));
    }

    #[test]
    fn version_splitting() {
        assert_eq!(split_cpv("a/b-1.0"), Some(("a/b", "1.0")));
        assert_eq!(
            split_cpv("a/b-c-2-1.0a_rc3-r2"),
            Some(("a/b-c-2", "1.0a_rc3-r2"))
        );
        assert_eq!(split_cpv("a/b-9999"), Some(("a/b", "9999")));
        assert_eq!(split_cpv("a/b"), None);
        assert!(!is_version("1.0_foo"));
        assert!(!is_version("100dpi-1.0"));
    }
}
