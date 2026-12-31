//! Inventory, safety assessments and explicitly authorized cleanup.
mod accounting;
pub mod cleanup;
mod config;
mod git;
mod model;
mod platform;
mod rules;
mod scan;

pub use config::*;
pub use model::*;
use rayon::prelude::*;
pub use rules::RULES;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Instant, SystemTime},
};

/// One set of counters per scan. Progress never participates in safety decisions.
pub struct ScanProgress {
    started: Instant,
    entries: AtomicUsize,
    total: AtomicUsize,
    completed: AtomicUsize,
}

impl Default for ScanProgress {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            entries: AtomicUsize::new(0),
            total: AtomicUsize::new(usize::MAX),
            completed: AtomicUsize::new(0),
        }
    }
}

#[derive(serde::Serialize)]
pub struct ProgressSnapshot {
    pub stage: &'static str,
    pub elapsed_seconds: u64,
    pub entries: usize,
    pub total: usize,
    pub completed: usize,
}

impl ScanProgress {
    fn visit(&self) {
        self.entries.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let completed = self.completed.load(Ordering::Acquire);
        let total = self.total.load(Ordering::Acquire);
        let stage = match total {
            usize::MAX => "discovery",
            n if n == completed => "accounting",
            _ => "measuring",
        };
        ProgressSnapshot {
            stage,
            elapsed_seconds: self.started.elapsed().as_secs(),
            entries: self.entries.load(Ordering::Relaxed),
            total: if total == usize::MAX { 0 } else { total },
            completed,
        }
    }
}

pub fn scan(config: &Config, scope: &Scope) -> Result<ScanReport, String> {
    inventory(config, scope, None, None)
}
pub fn scan_with_progress(
    config: &Config,
    scope: &Scope,
    progress: &ScanProgress,
) -> Result<ScanReport, String> {
    inventory(config, scope, None, Some(progress))
}
fn inventory(
    config: &Config,
    scope: &Scope,
    request: Option<&cleanup::Request>,
    progress: Option<&ScanProgress>,
) -> Result<ScanReport, String> {
    config.validate()?;
    if scope.rule.as_deref().is_some_and(|r| !RULES.contains(&r)) {
        return Err("unknown scan rule".into());
    }
    let now = SystemTime::now();
    let boundaries = rules::Boundaries::new(scope, config);
    let (mut candidates, mut issues) =
        rules::Discovery::new(config, scope, &boundaries).collect(progress);
    if let Some(req) = request {
        candidates.retain(|c| req.selects(c));
    }
    let processes = platform::snapshot()
        .map_err(|e| issues.push(e.to_string()))
        .ok();
    let scanner = scan::Scanner {
        progress,
        read_only: request.is_none(),
        config,
        boundaries: &boundaries,
        now,
        processes,
        ledger: Default::default(),
        allow_unlock: request.is_some_and(|r| r.allow_unlock),
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(config.scan.max_threads)
        .build()
        .map_err(|e| e.to_string())?;
    if let Some(p) = progress {
        p.total.store(candidates.len(), Ordering::Release);
    }
    let results: Vec<_> = pool.install(|| {
        candidates
            .par_iter()
            .enumerate()
            .map(|(i, c)| {
                let result = scanner.measure(i, c);
                if let Some(p) = progress {
                    p.completed.fetch_add(1, Ordering::Release);
                }
                result
            })
            .collect()
    });
    let mut targets = vec![];
    for (target, errors) in results {
        let mut target = target;
        if let Some(req) = request {
            for action in &mut target.actions {
                action.default = req.action_for(&target.kind) == action.action;
            }
        }
        targets.push(target);
        issues.extend(errors);
    }
    let summary = scanner.ledger.finish(&mut targets, &mut issues);
    targets.sort_by(|a, b| {
        b.size
            .exclusive_bytes
            .cmp(&a.size.exclusive_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(ScanReport {
        schema_version: "1.0",
        dry_run: true,
        scanned_at: humantime::format_rfc3339(now).to_string(),
        complete: issues.is_empty(),
        issues,
        targets,
        summary,
    })
}
