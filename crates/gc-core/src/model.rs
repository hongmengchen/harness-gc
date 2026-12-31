use crate::platform::FileIdentity;
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    BrokenGitPointer,
}
impl FindingCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::BrokenGitPointer => "broken_git_pointer",
        }
    }
}
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct ReclaimEstimate {
    pub logical_bytes: u64,
    pub exclusive_bytes: u64,
    pub shared_bytes: u64,
    pub unknown_files: u64,
}

impl ReclaimEstimate {
    pub(crate) fn add(&mut self, other: Self) {
        self.logical_bytes += other.logical_bytes;
        self.exclusive_bytes += other.exclusive_bytes;
        self.shared_bytes += other.shared_bytes;
        self.unknown_files += other.unknown_files;
    }
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Worktree,
    Temp,
    History,
    Artifact,
    StaleRegistration,
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum CleanupAction {
    ArtifactOnly,
    RemoveWorktree,
    RemoveCache,
    PruneMetadata,
    AuditOnly,
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum SafetyStatus {
    Eligible,
    Blocked,
    Unknown,
    ReportOnly,
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Finding {
    pub code: &'static str,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<PathBuf>,
    pub message: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ActionAssessment {
    pub action: CleanupAction,
    pub status: SafetyStatus,
    pub reasons: Vec<&'static str>,
    pub estimate: ReclaimEstimate,
    pub default: bool,
}

#[derive(Debug, Serialize)]
pub struct Artifact {
    pub status: SafetyStatus,
    pub reasons: Vec<&'static str>,
    #[serde(skip)]
    pub(crate) identity: Option<FileIdentity>,
    pub name: PathBuf,
    pub size: ReclaimEstimate,
}

#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct GitAudit {
    #[serde(skip)]
    pub(crate) head: String,
    #[serde(skip)]
    pub(crate) main: PathBuf,
    #[serde(skip)]
    pub(crate) admin: PathBuf,
    #[serde(skip)]
    pub(crate) lock_reason: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub locked: bool,
    pub dirty_count: usize,
    pub ahead: Option<u64>,
    pub reachable: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ScanTarget {
    #[serde(skip)]
    pub(crate) identity: Option<FileIdentity>,
    #[serde(skip)]
    pub(crate) registration: Option<crate::git::Stale>,
    pub id: String,
    pub rule: &'static str,
    pub kind: TargetKind,
    pub path: PathBuf,
    pub last_write: Option<String>,
    pub size: ReclaimEstimate,
    pub artifacts: Vec<Artifact>,
    pub findings: Vec<Finding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitAudit>,
    pub actions: Vec<ActionAssessment>,
}

#[derive(Debug, Serialize, Default)]
pub struct Summary {
    pub total_targets: usize,
    pub total_size: ReclaimEstimate,
    pub reclaimable_default: ReclaimEstimate,
}

#[derive(Debug, Serialize)]
pub struct ScanReport {
    pub schema_version: &'static str,
    pub dry_run: bool,
    pub scanned_at: String,
    pub complete: bool,
    pub issues: Vec<String>,
    pub targets: Vec<ScanTarget>,
    pub summary: Summary,
}
