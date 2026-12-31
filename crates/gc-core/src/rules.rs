use crate::{
    config::*,
    model::TargetKind::{self, *},
    platform::*,
};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};
use walkdir::WalkDir;

pub const RULES: &[&str] = &[
    "codex.worktree",
    "claude.worktree",
    "cursor.worktree",
    "git.stale_registration",
    "runtime.pyinstaller",
    "runtime.playwright",
    "playwright.browsers",
    "claude.debug",
    "claude.shell_snapshots",
    "claude.file_history",
    "claude.sessions",
    "opencode.snapshot",
    "context.database",
    "artifact.cargo",
    "artifact.node",
    "artifact.next",
    "artifact.dist",
    "artifact.turbo",
];

pub struct Candidate {
    pub registration: Option<crate::git::Stale>,
    pub path: PathBuf,
    pub kind: TargetKind,
    pub rule: &'static str,
    pub activity: Option<SystemTime>,
    pub incomplete: bool,
}
impl Candidate {
    pub fn id(&self) -> String {
        format!("{}:{}", self.rule, key(&self.path).display())
    }
    pub fn new(path: &Path, kind: TargetKind, rule: &'static str) -> Self {
        Self {
            path: path.into(),
            registration: None,
            kind,
            rule,
            activity: None,
            incomplete: false,
        }
    }
}

pub fn artifact_rule(path: &Path) -> Option<&'static str> {
    let parent = path.parent()?;
    let (marker, rule) = match path.file_name()?.to_str()? {
        "target" => ("Cargo.toml", "artifact.cargo"),
        "node_modules" => ("package.json", "artifact.node"),
        ".next" => ("package.json", "artifact.next"),
        "dist" => ("package.json", "artifact.dist"),
        ".turbo" => ("package.json", "artifact.turbo"),
        _ => return None,
    };
    fs::symlink_metadata(parent.join(marker))
        .ok()
        .filter(|m| m.is_file() && !is_boundary(m))
        .map(|_| rule)
}

pub struct Boundaries {
    protected: Vec<PathBuf>,
    excluded: Vec<PathBuf>,
    projects: PathBuf,
}
impl Boundaries {
    pub fn new(scope: &Scope, config: &Config) -> Self {
        Self {
            protected: [
                ".codex/config.toml",
                ".claude.json",
                ".claude/settings.json",
                ".claude/settings.local.json",
                ".claude/.mcp.json",
                ".config/hmck/harness-gc/config.toml",
            ]
            .map(|s| key(&scope.home.join(s)))
            .to_vec(),
            projects: key(&scope.home.join(".claude/projects")),
            excluded: config.exclude.paths.iter().map(|p| key(p)).collect(),
        }
    }
    pub fn skip(&self, path: &Path) -> bool {
        let p = key(path);
        self.excluded
            .iter()
            .chain(&self.protected)
            .any(|root| p.starts_with(root))
            || p.strip_prefix(&self.projects)
                .is_ok_and(|rel| rel.iter().nth(1).is_some_and(|n| n == "memory"))
    }
    pub fn has_descendant(&self, path: &Path) -> bool {
        let p = key(path);
        self.projects.starts_with(&p)
            || p.starts_with(&self.projects)
            || self
                .protected
                .iter()
                .chain(&self.excluded)
                .any(|f| f.starts_with(&p))
    }
    pub fn protects_tree(&self, path: &Path) -> bool {
        let p = key(path);
        self.skip(path)
            || self.protected.iter().any(|file| file.starts_with(&p))
            || self.projects.starts_with(&p)
            || p.parent() == Some(&self.projects)
    }
}

pub fn walk(path: &Path) -> walkdir::IntoIter {
    WalkDir::new(path)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
}

pub struct Discovery<'a> {
    progress: Option<&'a crate::ScanProgress>,
    config: &'a Config,
    scope: &'a Scope,
    boundaries: &'a Boundaries,
    candidates: Vec<Candidate>,
    seen: HashSet<PathBuf>,
    pub issues: Vec<String>,
}
impl<'a> Discovery<'a> {
    pub fn new(config: &'a Config, scope: &'a Scope, boundaries: &'a Boundaries) -> Self {
        Self {
            config,
            scope,
            boundaries,
            candidates: vec![],
            progress: None,
            seen: HashSet::new(),
            issues: vec![],
        }
    }
    fn wants(&self, category: &str) -> bool {
        self.scope.category.as_deref().is_none_or(|c| c == category)
    }
    fn push(&mut self, mut c: Candidate) {
        c.path = display_path(&c.path);
        if self.scope.rule.as_deref().is_none_or(|r| r == c.rule)
            && !self.boundaries.skip(&c.path)
            && self.seen.insert(key(&c.path))
        {
            self.candidates.push(c);
        }
    }
    fn available(&mut self, p: &Path, required: bool) -> bool {
        if self.boundaries.skip(p) {
            return false;
        }
        match normal_path(p) {
            Ok(ok) => ok,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !required => false,
            Err(e) => {
                self.issues.push(format!("{}: {e}", p.display()));
                false
            }
        }
    }
    fn children(&mut self, p: &Path) -> Vec<PathBuf> {
        if !self.available(p, false) {
            return vec![];
        }
        let mut result = vec![];
        for entry in WalkDir::new(p)
            .min_depth(1)
            .max_depth(1)
            .follow_links(false)
            .follow_root_links(false)
        {
            if let Some(p) = self.progress {
                p.visit();
            }
            match entry {
                Ok(e) if !self.boundaries.skip(e.path()) => match e.metadata() {
                    Ok(m) if !is_boundary(&m) => result.push(e.into_path()),
                    Err(err) => self.issues.push(format!("{}: {err}", e.path().display())),
                    _ => (),
                },
                Err(e) => self.issues.push(e.to_string()),
                _ => (),
            }
        }
        result
    }
    fn global(&mut self) {
        let home = &self.scope.home;
        if self.wants("worktrees") && self.config.worktrees.codex {
            for group in self.children(&home.join(".codex/worktrees")) {
                if !group.is_dir() {
                    continue;
                }
                let has_git_file = |dir: &Path| {
                    fs::symlink_metadata(dir.join(".git"))
                        .is_ok_and(|m| m.is_file() && !is_boundary(&m))
                };
                if has_git_file(&group) {
                    self.push(Candidate::new(&group, Worktree, "codex.worktree"));
                    continue;
                }
                let hex = group
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit());
                for p in self.children(&group) {
                    if p.is_dir() && (hex || has_git_file(&p)) {
                        self.push(Candidate::new(&p, Worktree, "codex.worktree"));
                    }
                }
            }
        }
        if self.wants("temp") {
            let mut temps = vec![self.scope.temp.clone()];
            if let Some(local) = &self.scope.local_app_data {
                let other = local.join("Temp");
                if key(&other) != key(&self.scope.temp) {
                    temps.push(other);
                }
                let browsers = local.join("ms-playwright");
                if self.config.runtime.playwright_browsers && self.available(&browsers, false) {
                    self.push(Candidate::new(&browsers, Temp, "playwright.browsers"));
                }
            }
            let mut visited = HashSet::new();
            for temp in temps {
                if !self.available(&temp, false) {
                    continue;
                }
                let temp = match long_name(&temp) {
                    Ok(dir) => dir,
                    Err(e) => {
                        self.issues.push(format!("{}: {e}", temp.display()));
                        continue;
                    }
                };
                if !visited.insert(key(&temp)) {
                    continue;
                }
                for p in self.children(&temp) {
                    let name = p.file_name().unwrap().to_string_lossy().to_lowercase();
                    if self.config.runtime.pyinstaller && name.starts_with("_mei") && p.is_dir() {
                        self.push(Candidate::new(&p, Temp, "runtime.pyinstaller"));
                    }
                    if self.config.runtime.playwright_temp && name.starts_with("playwright") {
                        self.push(Candidate::new(&p, Temp, "runtime.playwright"));
                    }
                }
            }
        }
        if !self.wants("history") {
            return;
        }
        for (dir, rule) in [
            ("debug", "claude.debug"),
            ("shell-snapshots", "claude.shell_snapshots"),
            ("file-history", "claude.file_history"),
        ] {
            for p in self.children(&home.join(".claude").join(dir)) {
                self.push(Candidate::new(&p, History, rule));
            }
        }
        let snapshots = home.join(".local/share/opencode/snapshot");
        if self.available(&snapshots, false) {
            self.push(Candidate::new(&snapshots, History, "opencode.snapshot"));
        }
        for (folder, rule) in [
            (".claude/projects", "claude.sessions"),
            (".context-mode", "context.database"),
        ] {
            let root = home.join(folder);
            if !self.available(&root, false) {
                continue;
            }
            let mut entries = walk(&root);
            while let Some(item) = entries.next() {
                if let Some(p) = self.progress {
                    p.visit();
                }
                let e = match item {
                    Ok(e) => e,
                    Err(e) => {
                        self.issues.push(e.to_string());
                        continue;
                    }
                };
                if self.boundaries.skip(e.path()) || !self.traversable(&e) {
                    if e.file_type().is_dir() {
                        entries.skip_current_dir();
                    }
                    continue;
                }
                if !e.file_type().is_file() {
                    continue;
                }
                let found = if rule == "claude.sessions" {
                    e.path().extension().is_some_and(|s| s == "jsonl")
                        && e.metadata().is_ok_and(|m| {
                            m.len() >= self.config.claude.large_session_mb.saturating_mul(1 << 20)
                        })
                } else {
                    e.file_name() == "context.db"
                };
                if found {
                    self.push(Candidate::new(e.path(), History, rule));
                }
            }
        }
    }
    fn traversable(&mut self, entry: &walkdir::DirEntry) -> bool {
        match entry.metadata() {
            Ok(m) => !is_boundary(&m),
            Err(e) => {
                self.issues.push(e.to_string());
                false
            }
        }
    }
    fn development(&mut self, root: &Path) {
        if !self.available(root, true) {
            return;
        }
        let before = self.issues.len();
        let mut projects = HashMap::<PathBuf, SystemTime>::new();
        let mut artifacts = vec![];
        let mut entries = walk(root);
        let check_descendants = self.boundaries.has_descendant(root);
        while let Some(item) = entries.next() {
            if let Some(p) = self.progress {
                p.visit();
            }
            let e = match item {
                Ok(e) => e,
                Err(e) => {
                    self.issues.push(e.to_string());
                    continue;
                }
            };
            let p = e.path();
            let dir = e.file_type().is_dir();
            if (check_descendants && self.boundaries.skip(p)) || !self.traversable(&e) {
                if dir {
                    entries.skip_current_dir();
                }
                continue;
            }
            if e.file_name() == ".git" {
                if dir {
                    entries.skip_current_dir();
                    if self.wants("worktrees") && self.available(&p.join("worktrees"), false) {
                        match crate::git::stale(p.parent().unwrap()) {
                            Ok(paths) => {
                                for stale in paths {
                                    let mut c = Candidate::new(
                                        &stale.path,
                                        StaleRegistration,
                                        "git.stale_registration",
                                    );
                                    c.registration = Some(stale);
                                    self.push(c);
                                }
                            }
                            Err(_) => self
                                .issues
                                .push(format!("{}: worktree registry unavailable", p.display())),
                        }
                    }
                }
                continue;
            }
            if dir {
                if e.file_name() == "worktrees" {
                    let (enabled, rule) = match p
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|s| s.to_str())
                    {
                        Some(".claude") => (self.config.worktrees.claude, "claude.worktree"),
                        Some(".cursor") => (self.config.worktrees.cursor, "cursor.worktree"),
                        Some(".codex") => {
                            entries.skip_current_dir();
                            continue;
                        }
                        _ => (false, ""),
                    };
                    if !rule.is_empty() {
                        entries.skip_current_dir();
                        if enabled && self.wants("worktrees") {
                            for child in self.children(p) {
                                if child.is_dir() {
                                    self.push(Candidate::new(&child, Worktree, rule));
                                }
                            }
                        }
                        continue;
                    }
                }
                if let Some(rule) = artifact_rule(p) {
                    entries.skip_current_dir();
                    if self.wants("artifacts") {
                        artifacts.push(Candidate::new(p, Artifact, rule));
                    }
                    continue;
                }
                if matches!(
                    e.file_name().to_str(),
                    Some("node_modules" | ".pnpm-store" | ".venv" | ".pnpm")
                ) {
                    entries.skip_current_dir();
                    continue;
                }
                if ["Cargo.toml", "package.json"].iter().any(|n| {
                    fs::symlink_metadata(p.join(n)).is_ok_and(|m| m.is_file() && !is_boundary(&m))
                }) {
                    projects.insert(p.to_owned(), SystemTime::UNIX_EPOCH);
                }
            }
            if let Some(project) = p.ancestors().find(|a| projects.contains_key(*a)) {
                match e.metadata().ok().and_then(|m| m.modified().ok()) {
                    Some(changed) => {
                        let latest = projects.get_mut(project).unwrap();
                        *latest = (*latest).max(changed);
                    }
                    None => self
                        .issues
                        .push(format!("{}: unknown activity", p.display())),
                }
            }
        }
        for mut c in artifacts {
            c.activity = projects.get(c.path.parent().unwrap()).copied();
            c.incomplete = self.issues.len() != before;
            self.push(c);
        }
    }
    pub fn project_activity(mut self, path: &Path) -> Option<SystemTime> {
        self.development(path.parent()?);
        self.candidates
            .into_iter()
            .find(|c| c.path == path && !c.incomplete)?
            .activity
    }
    pub fn collect(
        mut self,
        progress: Option<&'a crate::ScanProgress>,
    ) -> (Vec<Candidate>, Vec<String>) {
        self.progress = progress;
        self.global();
        if self.wants("artifacts") || self.wants("worktrees") {
            let mut roots = self.config.scan.code_roots.clone();
            roots.sort_by_key(|p| p.components().count());
            let mut visited = Vec::<PathBuf>::new();
            for root in roots {
                match std::path::absolute(root) {
                    Ok(p) => {
                        let p = display_path(&p);
                        if !self.available(&p, true) {
                            continue;
                        }
                        let p = match long_name(&p) {
                            Ok(dir) => dir,
                            Err(e) => {
                                self.issues.push(format!("{}: {e}", p.display()));
                                continue;
                            }
                        };
                        let k = key(&p);
                        if !visited.iter().any(|other| k.starts_with(other)) {
                            self.development(&p);
                            visited.push(k);
                        }
                    }
                    Err(e) => self.issues.push(e.to_string()),
                }
            }
        }
        self.candidates.sort_by_key(|c| c.path.components().count());
        let mut roots = HashSet::new();
        self.candidates.retain(|c| {
            let path = key(&c.path);
            if path.ancestors().skip(1).any(|a| roots.contains(a)) {
                return false;
            }
            roots.insert(path);
            true
        });
        (self.candidates, self.issues)
    }
}
