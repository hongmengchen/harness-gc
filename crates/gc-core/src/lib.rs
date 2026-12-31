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
use std::time::SystemTime;

pub fn scan(config: &Config, scope: &Scope) -> Result<ScanReport, String> {
    inventory(config, scope, None)
}
fn inventory(
    config: &Config,
    scope: &Scope,
    request: Option<&cleanup::Request>,
) -> Result<ScanReport, String> {
    config.validate()?;
    if scope.rule.as_deref().is_some_and(|r| !RULES.contains(&r)) {
        return Err("unknown scan rule".into());
    }
    let now = SystemTime::now();
    let boundaries = rules::Boundaries::new(scope, config);
    let (mut candidates, mut issues) = rules::Discovery::new(config, scope, &boundaries).collect();
    if let Some(req) = request {
        candidates.retain(|c| req.selects(c));
    }
    let processes = platform::snapshot()
        .map_err(|e| issues.push(e.to_string()))
        .ok();
    let scanner = scan::Scanner {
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
    let results: Vec<_> = pool.install(|| {
        candidates
            .par_iter()
            .enumerate()
            .map(|(i, c)| scanner.measure(i, c))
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
