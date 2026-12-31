//! Only the planner can bind actions to filesystem paths. Applied plans are consumed.
mod audit;
mod backend;
mod worktree;
use crate::{
    platform::{self, FileIdentity},
    rules::{Boundaries, Candidate, Discovery},
    *,
};
use CleanupAction::*;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    time::{Instant, SystemTime},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DisposalStrategy {
    Trash,
    Permanent,
}

#[derive(Debug, Default)]
pub struct Request {
    pub targets: Vec<String>,
    pub action: Option<CleanupAction>,
    pub strategy: Option<DisposalStrategy>,
    pub allow_unlock: bool,
}
impl Request {
    pub(crate) fn action_for(&self, kind: &TargetKind) -> CleanupAction {
        self.action.unwrap_or(match kind {
            TargetKind::Artifact | TargetKind::Worktree => ArtifactOnly,
            TargetKind::StaleRegistration => RemoveCache,
            _ => RemoveCache,
        })
    }
    pub(crate) fn selects(&self, c: &Candidate) -> bool {
        if !self.targets.is_empty() {
            return self.targets.contains(&c.id());
        }
        match self.action {
            Some(PruneMetadata) => c.kind == TargetKind::StaleRegistration,
            Some(ArtifactOnly) => matches!(c.kind, TargetKind::Artifact | TargetKind::Worktree),
            Some(RemoveWorktree | AuditOnly) => false,
            _ => {
                c.kind != TargetKind::StaleRegistration
                    && c.rule != "claude.file_history"
                    && !matches!(
                        c.rule,
                        "context.database"
                            | "opencode.snapshot"
                            | "claude.sessions"
                            | "playwright.browsers"
                    )
                    && (self.action.is_none()
                        || matches!(c.kind, TargetKind::Temp | TargetKind::History))
            }
        }
    }
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Planned,
    Blocked,
    Removed,
    Recycled,
    Failed,
    Partial,
}
#[derive(Debug, Serialize, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    pub identity: FileIdentity,
}
#[derive(Debug, Serialize, Clone)]
pub struct ExecutionItem {
    pub id: String,
    pub path: PathBuf,
    pub action: CleanupAction,
    pub strategy: Option<DisposalStrategy>,
    pub identity: Option<FileIdentity>,
    pub head: Option<String>,
    pub approved: Vec<Snapshot>,
    pub estimated_bytes: u64,
    pub elapsed_ms: u64,
    pub status: Outcome,
    pub reasons: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct ExecutionReport {
    pub schema_version: &'static str,
    pub dry_run: bool,
    pub timestamp: String,
    pub complete: bool,
    pub estimated_bytes: u64,
    pub items: Vec<ExecutionItem>,
    pub recommendations: Vec<&'static str>,
    pub issues: Vec<String>,
}
impl ExecutionReport {
    pub fn exit_code(&self) -> u8 {
        if !self.complete {
            return 3;
        }
        if self.dry_run {
            return 0;
        }
        let success = self
            .items
            .iter()
            .any(|i| matches!(i.status, Outcome::Removed | Outcome::Recycled));
        let blocked = self.items.iter().any(|i| i.status == Outcome::Blocked);
        let failed =
            self.items.iter().any(|i| i.status == Outcome::Failed) || !self.issues.is_empty();
        if self.items.iter().any(|i| i.status == Outcome::Partial)
            || (success && (blocked || failed))
        {
            5
        } else if failed {
            1
        } else if blocked {
            4
        } else {
            0
        }
    }
}

pub struct ValidatedPlan {
    config: Config,
    scope: Scope,
    request: Request,
    original: Vec<ScanTarget>,
    report: ExecutionReport,
    prune_groups: BTreeMap<PathBuf, Vec<usize>>,
}
fn approved(t: &ScanTarget, action: CleanupAction) -> Vec<Snapshot> {
    if action == ArtifactOnly && t.kind == TargetKind::Worktree {
        return t
            .artifacts
            .iter()
            .filter(|a| a.status == SafetyStatus::Eligible)
            .filter_map(|a| {
                Some(Snapshot {
                    path: t.path.join(&a.name),
                    identity: a.identity?,
                })
            })
            .collect();
    }
    t.identity
        .map(|identity| Snapshot {
            path: t
                .registration
                .as_ref()
                .map_or_else(|| t.path.clone(), |r| r.admin.clone()),
            identity,
        })
        .into_iter()
        .collect()
}
fn records<'a>(targets: &'a [ScanTarget], indices: &[usize]) -> Vec<&'a git::Stale> {
    indices
        .iter()
        .map(|&i| {
            targets[i]
                .registration
                .as_ref()
                .expect("stale registration")
        })
        .collect()
}
fn stamp() -> String {
    humantime::format_rfc3339(SystemTime::now()).to_string()
}
fn blocked(item: &mut ExecutionItem, reason: &str) {
    item.status = Outcome::Blocked;
    item.reasons.push(reason.into());
}

pub fn prepare(config: &Config, scope: &Scope, request: Request) -> Result<ValidatedPlan, String> {
    if request.action == Some(RemoveWorktree) && request.targets.is_empty() {
        return Err("--remove-worktree requires --target".into());
    }
    if request.allow_unlock && request.action != Some(RemoveWorktree) {
        return Err("--allow-unlock requires --remove-worktree".into());
    }
    if request.action == Some(AuditOnly)
        || (matches!(request.action, Some(RemoveWorktree | PruneMetadata))
            && request.strategy.is_some())
    {
        return Err("invalid strategy for action".into());
    }
    let scan = inventory(config, scope, Some(&request), None)?;
    let mut report = ExecutionReport {
        schema_version: "1.0",
        dry_run: true,
        timestamp: scan.scanned_at,
        complete: scan.complete,
        estimated_bytes: scan.summary.reclaimable_default.exclusive_bytes,
        items: vec![],
        recommendations: vec![],
        issues: scan.issues,
    };
    let mut prune_groups = BTreeMap::<PathBuf, Vec<usize>>::new();
    for (index, t) in scan.targets.iter().enumerate() {
        let action = request.action_for(&t.kind);
        let assessment = t.actions.iter().find(|a| a.action == action);
        let mut item = ExecutionItem {
            id: t.id.clone(),
            path: t.path.clone(),
            action,
            strategy: matches!(action, RemoveCache | ArtifactOnly)
                .then_some(request.strategy.unwrap_or(DisposalStrategy::Trash)),
            identity: t.identity,
            head: t
                .git
                .as_ref()
                .map(|g| g.head.clone())
                .or_else(|| t.registration.as_ref().map(|r| r.head.clone())),
            approved: vec![],
            estimated_bytes: 0,
            elapsed_ms: 0,
            status: Outcome::Blocked,
            reasons: vec![],
        };
        if let Some(a) = assessment {
            item.reasons = a.reasons.iter().map(|s| s.to_string()).collect();
            if a.status == SafetyStatus::Eligible && t.identity.is_some() && scan.complete {
                item.status = Outcome::Planned;
                item.estimated_bytes = a.estimate.exclusive_bytes;
                item.approved = approved(t, action);
                if let Some(reg) = &t.registration {
                    prune_groups
                        .entry(reg.repo.clone())
                        .or_default()
                        .push(index);
                }
                if report.recommendations.is_empty()
                    && ((t.rule == "artifact.node" && t.size.shared_bytes > 0)
                        || t.artifacts.iter().any(|a| {
                            a.name.ends_with("node_modules")
                                && a.size.shared_bytes > 0
                                && (action == RemoveWorktree || a.status == SafetyStatus::Eligible)
                        }))
                {
                    report.recommendations.push("Shared node_modules links detected. After cleanup you can run pnpm store prune manually.");
                }
            }
        } else {
            blocked(&mut item, "action_not_available");
        }
        report.items.push(item);
    }
    for indices in prune_groups.values() {
        if worktree::check_prune(&records(&scan.targets, indices)).is_err() {
            for &i in indices {
                blocked(&mut report.items[i], "prune_scope_mismatch");
            }
        }
    }
    for id in &request.targets {
        if !report.items.iter().any(|i| &i.id == id) {
            report.items.push(ExecutionItem {
                id: id.clone(),
                path: PathBuf::new(),
                action: request.action.unwrap_or(ArtifactOnly),
                strategy: None,
                identity: None,
                head: None,
                approved: vec![],
                estimated_bytes: 0,
                elapsed_ms: 0,
                status: Outcome::Blocked,
                reasons: vec!["target_not_found".into()],
            });
        }
    }
    Ok(ValidatedPlan {
        config: config.clone(),
        scope: scope.clone(),
        request,
        original: scan.targets,
        report,
        prune_groups,
    })
}

fn changed() -> io::Error {
    io::Error::other("target changed since scan")
}
impl ValidatedPlan {
    pub fn preview(&self) -> &ExecutionReport {
        &self.report
    }
    fn recheck(&self, index: usize) -> io::Result<()> {
        let old = &self.original[index];
        let item = &self.report.items[index];
        if item.approved.is_empty() {
            return Err(changed());
        }
        let root = old.registration.as_ref().map_or(&old.path, |r| &r.admin);
        backend::verify(root, old.identity.ok_or_else(changed)?)?;
        for part in &item.approved {
            backend::verify(&part.path, part.identity)?;
        }
        let boundaries = Boundaries::new(&self.scope, &self.config);
        let processes = platform::snapshot()?;
        if boundaries.protects_tree(&old.path) || processes.active(root, old.rule) {
            return Err(changed());
        }
        if old.registration.is_some() {
            return Ok(());
        }
        let mut c = Candidate::new(&old.path, old.kind, old.rule);
        if old.kind == TargetKind::Artifact {
            if rules::artifact_rule(root) != Some(old.rule) {
                return Err(changed());
            }
            c.activity = Some(
                Discovery::new(&self.config, &self.scope, &boundaries)
                    .project_activity(root)
                    .ok_or_else(changed)?,
            );
        }
        let scanner = scan::Scanner {
            progress: None,
            read_only: false,
            config: &self.config,
            boundaries: &boundaries,
            processes: Some(processes),
            now: SystemTime::now(),
            ledger: Default::default(),
            allow_unlock: self.request.allow_unlock,
        };
        let (fresh, mut errors) = scanner.measure(0, &c);
        let mut targets = [fresh];
        scanner.ledger.finish(&mut targets, &mut errors);
        let fresh = &targets[0];
        if !errors.is_empty()
            || fresh
                .findings
                .iter()
                .any(|f| f.severity == Severity::Critical && !old.findings.contains(f))
            || fresh.identity != old.identity
            || fresh.git != old.git
            || fresh.last_write != old.last_write
            || fresh.size.logical_bytes != old.size.logical_bytes
            || fresh.size.unknown_files != old.size.unknown_files
            || approved(fresh, item.action) != item.approved
            || !fresh
                .actions
                .iter()
                .any(|a| a.action == item.action && a.status == SafetyStatus::Eligible)
        {
            return Err(changed());
        }
        Ok(())
    }
    fn apply_group(&mut self, indices: &[usize]) {
        let start = Instant::now();
        let first = indices[0];
        let checks = indices
            .iter()
            .try_for_each(|&i| self.recheck(i))
            .and_then(|()| {
                if self.report.items[first].action == PruneMetadata {
                    worktree::check_prune(&records(&self.original, indices))
                } else {
                    Ok(())
                }
            });
        let result = if let Err(e) = checks {
            for &i in indices {
                blocked(&mut self.report.items[i], &e.to_string());
            }
            Ok(Outcome::Blocked)
        } else {
            let item = &self.report.items[first];
            match item.action {
                PruneMetadata => worktree::prune(&records(&self.original, indices))
                    .map(|_| Outcome::Removed)
                    .map_err(|e| (Outcome::Failed, e)),
                RemoveWorktree => worktree::remove(
                    &item.path,
                    item.identity.expect("validated root"),
                    self.original[first].git.as_ref().unwrap(),
                    self.request.allow_unlock,
                )
                .map(|_| Outcome::Removed)
                .map_err(|e| (Outcome::Failed, e)),
                ArtifactOnly | RemoveCache => dispose_parts(item),
                AuditOnly => unreachable!(),
            }
        };
        for &index in indices {
            let item = &mut self.report.items[index];
            item.elapsed_ms = start.elapsed().as_millis() as u64;
            match &result {
                Ok(status) => item.status = *status,
                Err((status, e)) => {
                    item.status = *status;
                    item.reasons.push(e.to_string());
                }
            }
        }
    }
    pub fn apply(mut self) -> io::Result<ExecutionReport> {
        self.report.dry_run = false;
        self.report.timestamp = stamp();
        if !self.report.complete || self.report.items.is_empty() {
            return Ok(self.report);
        }
        let mut log = match audit::open(&self.scope) {
            Ok(file) => file,
            Err(e) => {
                for item in &mut self.report.items {
                    if item.status == Outcome::Planned {
                        blocked(item, "audit_unavailable");
                    }
                }
                self.report
                    .issues
                    .push(format!("Cannot open audit log: {e}"));
                return Ok(self.report);
            }
        };
        let mut logged = vec![false; self.report.items.len()];
        for index in 0..self.report.items.len() {
            if logged[index] {
                continue;
            }
            let item = &self.report.items[index];
            if item.status == Outcome::Planned {
                if let Some(reg) = &self.original[index].registration {
                    let group = self.prune_groups.remove(&reg.repo).unwrap();
                    self.apply_group(&group);
                    for i in group {
                        audit::append(&mut log, &self.report, i)?;
                        logged[i] = true;
                    }
                    continue;
                }
                self.apply_group(&[index]);
            }
            audit::append(&mut log, &self.report, index)?;
        }
        Ok(self.report)
    }
}
fn dispose_parts(item: &ExecutionItem) -> Result<Outcome, (Outcome, io::Error)> {
    let strategy = item.strategy.unwrap();
    for (i, part) in item.approved.iter().enumerate() {
        let mut changed = false;
        if let Err(e) = backend::dispose(&part.path, part.identity, strategy, &mut changed) {
            return Err((
                if i > 0 || changed {
                    Outcome::Partial
                } else {
                    Outcome::Failed
                },
                e,
            ));
        }
    }
    Ok(if strategy == DisposalStrategy::Trash {
        Outcome::Recycled
    } else {
        Outcome::Removed
    })
}
