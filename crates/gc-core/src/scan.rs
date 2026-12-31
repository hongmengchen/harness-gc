use crate::{
    accounting::*,
    config::Config,
    git,
    model::*,
    platform::{self, MetadataProvider, Native, Processes},
    rules::{self, Boundaries, Candidate},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Default)]
struct Decision {
    blocked: bool,
    uncertain: bool,
    reasons: Vec<&'static str>,
}
impl Decision {
    fn reason(&mut self, code: &'static str) {
        if !self.reasons.contains(&code) {
            self.reasons.push(code);
        }
    }
    fn block(&mut self, code: &'static str) {
        self.blocked = true;
        self.reason(code);
    }
    fn unknown(&mut self, code: &'static str) {
        self.uncertain = true;
        self.reason(code);
    }
    fn assess(
        &self,
        action: CleanupAction,
        default: bool,
        estimate: ReclaimEstimate,
    ) -> ActionAssessment {
        let status = if action == CleanupAction::AuditOnly {
            SafetyStatus::ReportOnly
        } else if self.blocked {
            SafetyStatus::Blocked
        } else if self.uncertain {
            SafetyStatus::Unknown
        } else {
            SafetyStatus::Eligible
        };
        ActionAssessment {
            action,
            status,
            default,
            estimate,
            reasons: self.reasons.clone(),
        }
    }
}

pub struct Scanner<'a> {
    pub progress: Option<&'a crate::ScanProgress>,
    pub read_only: bool,
    pub config: &'a Config,
    pub boundaries: &'a Boundaries,
    pub now: SystemTime,
    pub processes: Option<Processes>,
    pub ledger: Ledger,
    pub allow_unlock: bool,
}

struct Inventory<'a> {
    scanner: &'a Scanner<'a>,
    index: usize,
    c: &'a Candidate,
    latest: Option<SystemTime>,
    body: ReclaimEstimate,
    artifacts: Vec<Artifact>,
    findings: Vec<Finding>,
    git: Option<git::Evidence>,
    soft: Decision,
    child: Option<Decision>,
    identity: Option<platform::FileIdentity>,
    full: Decision,
    errors: Vec<String>,
}
impl Scanner<'_> {
    pub fn measure(&self, index: usize, c: &Candidate) -> (ScanTarget, Vec<String>) {
        let mut inv = Inventory {
            scanner: self,
            index,
            c,
            latest: c.activity,
            body: ReclaimEstimate::default(),
            artifacts: vec![],
            findings: vec![],
            git: None,
            soft: Decision::default(),
            child: None,
            identity: None,
            full: Decision::default(),
            errors: vec![],
        };
        if let Some(reg) = &c.registration {
            inv.identity = platform::identity(&reg.admin).ok();
            if inv.identity.is_none() {
                inv.full.unknown("missing_identity");
            }
        } else if !platform::normal_path(&c.path).unwrap_or(false) {
            inv.fail(&c.path, "unavailable_root");
        } else {
            inv.identity = platform::identity(&c.path).ok();
            if inv.identity.is_none() {
                inv.fail(&c.path, "missing_identity");
            }
            inv.guards();
            inv.visit(&c.path);
            if c.rule == "context.database" {
                for name in ["context.db-wal", "context.db-shm"] {
                    let sidecar = c.path.with_file_name(name);
                    match fs::symlink_metadata(&sidecar) {
                        Ok(m) if m.is_file() && !platform::is_boundary(&m) => inv.visit(&sidecar),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        _ => inv.fail(&sidecar, "invalid_sidecar"),
                    }
                }
            }
        }
        inv.finish()
    }
}

impl Inventory<'_> {
    fn finding(
        &mut self,
        code: &'static str,
        severity: Severity,
        path: Option<&Path>,
        message: &'static str,
    ) {
        let relative_path = path.map(|p| {
            p.strip_prefix(&self.c.path)
                .ok()
                .filter(|s| !s.as_os_str().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(p.file_name().unwrap_or_default()))
        });
        self.findings.push(Finding {
            code,
            severity,
            relative_path,
            message,
        });
    }
    fn fail(&mut self, path: &Path, code: &'static str) {
        if self.errors.len() < 8 {
            self.errors.push(format!("{}: {code}", path.display()));
            self.finding(code, Severity::Warning, Some(path), "Evidence incomplete");
        }
        self.child.as_mut().unwrap_or(&mut self.soft).unknown(code);
        self.full.unknown(code);
    }
    fn block_both(&mut self, code: &'static str, path: Option<&Path>, msg: &'static str) {
        self.child.as_mut().unwrap_or(&mut self.soft).block(code);
        self.full.block(code);
        self.finding(code, Severity::Warning, path, msg);
    }
    fn git_failure(&mut self) {
        if git::broken_pointer(&self.c.path) {
            self.block_both(
                FindingCode::BrokenGitPointer.as_str(),
                None,
                "Git metadata points to a missing repository",
            );
        } else {
            self.soft.unknown("git_unavailable");
            self.full.unknown("git_unavailable");
            self.finding(
                "git_unavailable",
                Severity::Warning,
                None,
                "Unable to verify Git state",
            );
        }
    }
    fn finish_child(&mut self) {
        if let Some(decision) = self.child.take() {
            let artifact = self.artifacts.last_mut().unwrap();
            artifact.status = decision
                .assess(CleanupAction::ArtifactOnly, true, artifact.size)
                .status;
            artifact.reasons = decision.reasons;
            if artifact.status != SafetyStatus::Eligible {
                for &code in &artifact.reasons {
                    self.findings.push(Finding {
                        code,
                        severity: Severity::Warning,
                        relative_path: Some(artifact.name.clone()),
                        message: "Excluded from artifact cleanup",
                    });
                }
            }
        }
    }
    fn guards(&mut self) {
        let c = self.c;
        if self.scanner.boundaries.protects_tree(&c.path) {
            self.block_both("protected_path", None, "Protected user data");
        }
        if c.incomplete {
            self.soft.unknown("incomplete_scan");
        }
        match &self.scanner.processes {
            Some(snapshot) if snapshot.active(&c.path, c.rule) => {
                self.block_both("active_process", None, "Related process is running")
            }
            None => {
                self.soft.unknown("process_check_unavailable");
                self.full.unknown("process_check_unavailable");
            }
            _ => (),
        }
        if c.kind == TargetKind::Worktree {
            if fs::symlink_metadata(c.path.join(".git"))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                self.block_both("unregistered_worktree", None, "Missing Git worktree marker");
                return;
            }
            match git::audit(&c.path) {
                Ok(git) => {
                    let g = &git.summary;
                    if g.detached {
                        self.finding("detached_head", Severity::Info, None, "Detached HEAD");
                    }
                    if g.locked && !self.scanner.allow_unlock {
                        self.full.block("worktree_locked");
                    }
                    if g.dirty_count > 0 {
                        self.full.block("dirty");
                    }
                    if g.ahead.is_some_and(|n| n > 0) {
                        self.full.block("unpushed_commits");
                    }
                    if g.reachable == Some(false) {
                        self.full.block("unreachable_head");
                    }
                    if git.unmerged {
                        self.full.block("unmerged_commits");
                    }
                    if git.upstream_missing {
                        self.full.unknown("missing_upstream");
                    }
                    if git.hidden_changes {
                        self.full.unknown("hidden_index_changes");
                    }
                    if git.index_lock {
                        self.block_both("file_in_use", None, "Git index lock exists");
                    }
                    self.git = Some(git);
                }
                Err(_) => self.git_failure(),
            }
        } else if c.kind == TargetKind::Artifact {
            match git::tracked_artifact(&c.path) {
                Ok(true) => self.soft.block("tracked_artifact"),
                Err(_) => self.git_failure(),
                _ => (),
            }
            if c.rule == "artifact.dist" && !git::ignored_dist(&c.path) {
                self.soft.unknown("verify_regenerable");
            }
        }
    }
    fn sensitive(&mut self, path: &Path, rel: &Path, name: &str, in_artifact: bool) {
        if in_artifact && !name.starts_with(".env") {
            return;
        }
        let code = if matches!(name, ".env.example" | ".env.sample" | ".env.template") {
            self.finding(
                "env_template",
                Severity::Info,
                Some(path),
                "Environment template",
            );
            return;
        } else if matches!(
            name,
            "agents.md" | "claude.md" | ".mcp.json" | "mcp.json" | "settings.json"
        ) {
            if self.git.as_ref().is_some_and(|g| {
                g.tracked.contains(&platform::key(rel))
                    && g.summary.reachable == Some(true)
                    && g.summary.dirty_count == 0
                    && !g.hidden_changes
            }) {
                return;
            }
            "protected_path"
        } else if name.starts_with(".env")
            || matches!(
                name,
                ".npmrc"
                    | ".yarnrc"
                    | ".yarnrc.yml"
                    | ".netrc"
                    | "id_rsa"
                    | "id_ed25519"
                    | "settings.local.json"
                    | "mcp_config.json"
            )
            || [".pem", ".key", ".pfx", ".p12", ".jks", ".crt"]
                .iter()
                .any(|s| name.ends_with(s))
        {
            "sensitive_ignored_file"
        } else {
            return;
        };
        self.full.block(code);
        if let Some(child) = &mut self.child {
            child.block(code);
        } else if self.c.kind != TargetKind::Worktree {
            self.soft.block(code);
        }
        self.finding(
            code,
            Severity::Critical,
            Some(path),
            "Sensitive or unverified configuration",
        );
    }
    fn visit(&mut self, root: &Path) {
        let mut entries = rules::walk(root);
        let mut nested_roots = vec![];
        let check_descendants = self.scanner.boundaries.has_descendant(root);
        let mut active: Option<(usize, usize, bool)> = None;
        while let Some(item) = entries.next() {
            if let Some(p) = self.scanner.progress {
                p.visit();
            }
            let entry = match item {
                Ok(e) => e,
                Err(e) => {
                    self.body.unknown_files += 1;
                    self.fail(e.path().unwrap_or(root), "incomplete_scan");
                    continue;
                }
            };
            let path = entry.path();
            let dir = entry.file_type().is_dir();
            let depth = entry.depth();
            if active.is_some_and(|(d, _, _)| depth <= d) {
                self.finish_child();
                active = None;
            }

            if entry.file_name().eq_ignore_ascii_case(".git") && self.c.rule != "opencode.snapshot"
            {
                if dir {
                    entries.skip_current_dir();
                }
                if self.c.kind == TargetKind::Worktree && depth != 1 && active.is_none() {
                    nested_roots.push(path.parent().unwrap().to_owned());
                    self.full.block("nested_repository");
                    self.finding(
                        "nested_repository",
                        Severity::Warning,
                        Some(path),
                        "Nested Git repository",
                    );
                } else if self.c.kind != TargetKind::Worktree || depth != 1 {
                    self.block_both("nested_repository", Some(path), "Nested Git repository");
                }
                continue;
            }
            if check_descendants && self.scanner.boundaries.skip(path) {
                if dir {
                    entries.skip_current_dir();
                }
                self.block_both(
                    "protected_path",
                    Some(path),
                    "Protected or excluded subtree",
                );
                continue;
            }
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => {
                    if dir {
                        entries.skip_current_dir();
                    }
                    self.body.unknown_files += 1;
                    self.fail(path, "metadata_unavailable");
                    continue;
                }
            };
            if platform::is_boundary(&meta) || entry.file_type().is_symlink() {
                if dir {
                    entries.skip_current_dir();
                }
                if !self.findings.iter().any(|f| f.code == "reparse_point") {
                    self.finding(
                        "reparse_point",
                        Severity::Info,
                        Some(path),
                        "Links and junctions excluded",
                    );
                }
                continue;
            }
            let rel = path.strip_prefix(root).unwrap();
            if dir && self.c.kind == TargetKind::Worktree && active.is_none() && depth > 0 {
                if let Some(rule) = rules::artifact_rule(path) {
                    let mut decision = Decision::default();

                    let identity = platform::identity(path).ok();
                    if identity.is_none() {
                        decision.unknown("missing_identity");
                    }
                    let prefix = platform::key(rel);
                    if self
                        .git
                        .as_ref()
                        .is_some_and(|g| g.tracked.iter().any(|file| file.starts_with(&prefix)))
                    {
                        decision.block("tracked_artifact");
                    }
                    if rule == "artifact.dist" && !git::ignored_dist(path) {
                        decision.unknown("verify_regenerable");
                    }
                    self.child = Some(decision);
                    self.artifacts.push(Artifact {
                        identity,
                        status: SafetyStatus::Unknown,
                        reasons: vec![],
                        name: rel.into(),
                        size: ReclaimEstimate::default(),
                    });
                    active = Some((depth, self.artifacts.len(), rule != "artifact.dist"));
                }
            }
            if let Ok(time) = meta.modified() {
                self.latest = Some(self.latest.map_or(time, |last| last.max(time)));
            } else {
                self.fail(path, "unknown_age");
            }
            if dir {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let in_artifact = active.is_some_and(|(_, _, skip)| skip)
                || (self.c.kind == TargetKind::Artifact && self.c.rule != "artifact.dist");
            if !matches!(
                self.c.rule,
                "opencode.snapshot" | "context.database" | "claude.sessions"
            ) {
                self.sensitive(path, rel, &name, in_artifact);
            }
            if name == ".cargo-lock"
                || name == "context.db-wal"
                || (self.c.rule == "runtime.pyinstaller"
                    && (name.ends_with(".exe") || name.ends_with(".dll")))
                || (self.c.rule == "runtime.playwright" && name == "lockfile")
            {
                match platform::busy(path) {
                    Ok(true) => self.block_both("file_in_use", Some(path), "Sentinel is in use"),
                    Err(_) => self.fail(path, "lock_unknown"),
                    _ => (),
                }
            }
            let artifact = active.map_or(0, |(_, part, _)| part);
            let size = if artifact == 0 {
                &mut self.body
            } else {
                &mut self.artifacts[artifact - 1].size
            };
            let facts = if self.scanner.read_only {
                platform::scan_metadata(path)
            } else {
                Native.inspect(path)
            };
            match facts {
                Ok(facts) => self.scanner.ledger.record(
                    Part {
                        target: self.index,
                        artifact,
                    },
                    size,
                    facts,
                ),
                Err(_) => {
                    size.logical_bytes += meta.len();
                    size.unknown_files += 1;
                    self.fail(path, "metadata_unavailable");
                }
            }
        }
        self.finish_child();
        for artifact in &mut self.artifacts {
            if nested_roots
                .iter()
                .any(|nested| root.join(&artifact.name).starts_with(nested))
            {
                artifact.status = SafetyStatus::Blocked;
                artifact.reasons.push("nested_repository");
            }
        }
    }
    fn finish(mut self) -> (ScanTarget, Vec<String>) {
        use CleanupAction::*;
        let c = self.c;
        self.finish_child();
        let mut builds = ReclaimEstimate::default();
        let mut size = self.body;
        for a in &self.artifacts {
            size.add(a.size);
            if a.status == SafetyStatus::Eligible {
                builds.add(a.size);
            }
        }

        let audit = matches!(
            c.rule,
            "context.database" | "claude.sessions" | "opencode.snapshot" | "playwright.browsers"
        );
        if !audit && c.kind != TargetKind::StaleRegistration {
            let age = self.scanner.config.age(c.rule);
            if self.latest.is_none_or(|last| {
                self.scanner
                    .now
                    .duration_since(last)
                    .map_or(true, |elapsed| elapsed < age)
            }) {
                self.block_both(
                    "too_recent",
                    None,
                    "Recent activity within retention window",
                );
            }
        }
        let actions = if audit {
            let warning = match c.rule {
                "context.database"
                    if size.logical_bytes
                        >= self
                            .scanner
                            .config
                            .context_mode
                            .database_warning_mb
                            .saturating_mul(1 << 20) =>
                {
                    Some("large_database")
                }
                "opencode.snapshot"
                    if size.logical_bytes
                        >= self
                            .scanner
                            .config
                            .opencode
                            .snapshot_warning_mb
                            .saturating_mul(1 << 20) =>
                {
                    Some("large_snapshot")
                }
                "claude.sessions" => Some("large_session"),
                _ => None,
            };
            if let Some(code) = warning {
                self.finding(
                    code,
                    Severity::Warning,
                    None,
                    "Review retention or archive manually",
                );
                self.soft.reason(code);
            }
            vec![
                self.soft
                    .assess(AuditOnly, false, ReclaimEstimate::default()),
            ]
        } else {
            match c.kind {
                TargetKind::Worktree => {
                    if self.artifacts.is_empty() {
                        self.soft.block("no_artifacts");
                    } else if !self
                        .artifacts
                        .iter()
                        .any(|a| a.status == SafetyStatus::Eligible)
                    {
                        for child in &self.artifacts {
                            for reason in &child.reasons {
                                if child.status == SafetyStatus::Blocked {
                                    self.soft.block(reason);
                                } else {
                                    self.soft.unknown(reason);
                                }
                            }
                        }
                    } else if self
                        .artifacts
                        .iter()
                        .any(|a| a.status != SafetyStatus::Eligible)
                    {
                        self.soft.reason("safe_subset");
                    }
                    vec![
                        self.soft.assess(ArtifactOnly, true, builds),
                        self.full.assess(RemoveWorktree, false, size),
                    ]
                }
                TargetKind::Artifact => vec![self.soft.assess(ArtifactOnly, true, size)],
                TargetKind::StaleRegistration => vec![self.full.assess(PruneMetadata, false, size)],
                _ => vec![
                    self.soft
                        .assess(RemoveCache, c.rule != "claude.file_history", size),
                ],
            }
        };
        let id = c.id();
        let target = ScanTarget {
            identity: self.identity,
            registration: c.registration.clone(),
            id,
            rule: c.rule,
            kind: c.kind,
            path: c.path.clone(),
            last_write: self
                .latest
                .map(|t| humantime::format_rfc3339(t).to_string()),
            size,
            artifacts: self.artifacts,
            findings: self.findings,
            git: self.git.map(|g| g.summary),
            actions,
        };
        (target, self.errors)
    }
}
