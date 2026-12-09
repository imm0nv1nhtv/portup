//! Parser for `emerge --pretend` output.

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

/// Something emerge reported that a human must sort out.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Attention {
    pub kind: AttentionKind,
    pub detail: String,
}
