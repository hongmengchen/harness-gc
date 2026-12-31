use crate::{
    model::*,
    platform::{FileFacts, FileIdentity},
};
use std::{collections::HashMap, sync::Mutex};

// Part zero is the target body. Positive parts are one-based artifact indices.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub target: usize,
    pub artifact: usize,
}
struct Links {
    allocated: u64,
    total: u32,
    counts: Vec<(Part, u32)>,
}
#[derive(Default)]
pub struct Ledger {
    files: Mutex<HashMap<FileIdentity, Links>>,
}

impl Ledger {
    pub fn record(&self, part: Part, size: &mut ReclaimEstimate, file: FileFacts) {
        size.logical_bytes += file.logical;
        let Some(id) = file.id else {
            size.exclusive_bytes += file.allocated;
            return;
        };
        // The single-link fast path above does not acquire the ledger lock.
        let mut files = self.files.lock().unwrap();
        let row = files.entry(id).or_insert_with(|| Links {
            allocated: file.allocated,
            total: file.links,
            counts: Vec::with_capacity(1),
        });
        if row.allocated != file.allocated || row.total != file.links {
            row.total = 0;
        }
        if let Some((_, n)) = row.counts.iter_mut().find(|(p, _)| *p == part) {
            *n += 1;
        } else {
            row.counts.push((part, 1));
        }
    }

    pub fn finish(self, targets: &mut [ScanTarget], issues: &mut Vec<String>) -> Summary {
        let files = self.files.into_inner().unwrap();
        let mut summary = Summary {
            total_targets: targets.len(),
            ..Default::default()
        };
        for row in files.values() {
            if row.counts.iter().map(|(_, n)| n).sum::<u32>() > row.total {
                for (part, count) in &row.counts {
                    let t = &mut targets[part.target];
                    if t.size.unknown_files == 0 {
                        issues.push(format!("{}: inconsistent hard links", t.path.display()));
                    }
                    t.size.unknown_files += u64::from(*count);
                    if part.artifact > 0 {
                        t.artifacts[part.artifact - 1].size.unknown_files += u64::from(*count);
                    }
                    for action in &mut t.actions {
                        if action.status == SafetyStatus::Eligible {
                            action.status = SafetyStatus::Unknown;
                            action.reasons.push("unstable_links");
                        }
                        if action.action != CleanupAction::AuditOnly {
                            action.estimate.unknown_files += u64::from(*count);
                        }
                    }
                }
            }
        }
        for t in targets.iter() {
            summary.total_size.add(t.size);
            for a in &t.actions {
                if a.default && a.status == SafetyStatus::Eligible {
                    summary.reclaimable_default.add(a.estimate);
                }
            }
        }
        for mut row in files.into_values() {
            let hits: u32 = row.counts.iter().map(|(_, n)| n).sum();
            if hits > row.total {
                continue;
            }
            let account = |size: &mut ReclaimEstimate, n: u32| {
                if n == row.total {
                    size.exclusive_bytes += row.allocated;
                } else if n > 0 {
                    size.shared_bytes += row.allocated;
                }
            };
            account(&mut summary.total_size, hits);
            let mut selected = 0;
            row.counts.sort_unstable_by_key(|(p, _)| p.target);
            for group in row.counts.chunk_by(|a, b| a.0.target == b.0.target) {
                let t = &mut targets[group[0].0.target];
                let mut all = 0;
                let mut artifacts = 0;
                for &(part, n) in group {
                    all += n;
                    if part.artifact > 0 {
                        if t.artifacts[part.artifact - 1].status == SafetyStatus::Eligible {
                            artifacts += n;
                        }
                        account(&mut t.artifacts[part.artifact - 1].size, n);
                    }
                }
                account(&mut t.size, all);
                for action in &mut t.actions {
                    let count = match action.action {
                        CleanupAction::ArtifactOnly if t.kind == TargetKind::Worktree => artifacts,
                        CleanupAction::AuditOnly | CleanupAction::PruneMetadata => 0,
                        _ => all,
                    };
                    account(&mut action.estimate, count);
                    if action.default && action.status == SafetyStatus::Eligible {
                        selected += count;
                    }
                }
            }
            account(&mut summary.reclaimable_default, selected);
        }
        for t in targets {
            if t.size.shared_bytes > 0 {
                t.findings.push(Finding{code:"shared_links",severity:Severity::Info,relative_path:None,
                    message:"Shared allocation remains outside this target. For pnpm, consider pnpm store prune after cleanup."});
                for a in &mut t.actions {
                    if a.estimate.shared_bytes > 0 {
                        a.reasons.push("shared_links");
                    }
                }
            }
        }
        summary
    }
}
