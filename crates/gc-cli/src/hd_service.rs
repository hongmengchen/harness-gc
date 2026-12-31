//! One HD service owns the active scan and its single-use confirmation.
use super::{Options, settings};
use harness_gc_core::{
    CleanupAction, Config, SafetyStatus, ScanProgress, ScanReport, Scope, TargetKind,
    cleanup::{self, DisposalStrategy, ExecutionReport, Outcome, Request, ValidatedPlan},
    scan_with_progress,
};
use harness_native_plugin::{Handler, Result};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

struct Inventory {
    config: Config,
    scope: Scope,
    report: ScanReport,
}

enum Output {
    Inventory(Box<Inventory>),
    Preview(Box<ValidatedPlan>),
    Executed(ExecutionReport),
}

struct Job {
    phase: &'static str,
    progress: Option<Arc<ScanProgress>>,
    worker: JoinHandle<Result<Output>>,
}

#[derive(Default)]
pub struct Service {
    job: Option<Job>,
    inventory: Option<Box<Inventory>>,
    preview: Option<(String, Box<ValidatedPlan>)>,
    executed: Option<ExecutionReport>,
    error: Option<String>,
    revision: u64,
}

fn options(category: &str, root: &str) -> Result<(Config, Scope)> {
    if !matches!(
        category,
        "all" | "artifacts" | "worktrees" | "temp" | "history"
    ) {
        return Err("未知扫描范围".into());
    }
    let mut opts = Options {
        category: (category != "all").then(|| category.to_string()),
        ..Default::default()
    };
    if !root.is_empty() {
        let path = PathBuf::from(root);
        if category != "artifacts" || !path.is_absolute() || !path.is_dir() {
            return Err("请选择项目产物并输入现有目录的绝对路径".into());
        }
        opts.root.push(path);
    }
    let (mut config, scope) = settings(opts)?;
    // The CLI sample roots are machine-specific. Honor explicit configuration,
    // but allow global agents and temporary caches on a fresh HD installation.
    if root.is_empty()
        && !scope
            .home
            .join(".config/hmck/harness-gc/config.toml")
            .exists()
    {
        config.scan.code_roots.retain(|p| p.is_dir());
    }
    if category == "artifacts" && config.scan.code_roots.is_empty() {
        return Err("请输入项目根目录".into());
    }
    Ok((config, scope))
}

fn selection(report: &ScanReport, args: &[Value]) -> Result<Request> {
    if !report.complete {
        return Err("扫描未完成，请先检查范围".into());
    }
    let ids = args.first().and_then(Value::as_array).ok_or("缺少目标")?;
    if ids.is_empty() || ids.len() > report.targets.len() {
        return Err("请选择清理目标".into());
    }
    let mut request = Request::default();
    match args.get(1).and_then(Value::as_str) {
        Some("trash") => request.strategy = Some(DisposalStrategy::Trash),
        Some("permanent") => request.strategy = Some(DisposalStrategy::Permanent),
        Some("worktree") => request.action = Some(CleanupAction::RemoveWorktree),
        Some("prune") => request.action = Some(CleanupAction::PruneMetadata),
        _ => return Err("未知处理方式".into()),
    }
    let mut seen = HashSet::new();
    for id in ids {
        let id = id.as_str().ok_or("无效的目标 ID")?;
        let target = report
            .targets
            .iter()
            .find(|t| t.id == id)
            .ok_or("目标不在本次扫描范围内")?;
        let action = request.action.unwrap_or(match target.kind {
            TargetKind::Worktree | TargetKind::Artifact => CleanupAction::ArtifactOnly,
            _ => CleanupAction::RemoveCache,
        });
        if !seen.insert(id)
            || !target
                .actions
                .iter()
                .any(|a| a.action == action && a.status == SafetyStatus::Eligible)
        {
            return Err("目标重复或当前动作受保护".into());
        }
        request.targets.push(id.to_owned());
    }
    Ok(request)
}

impl Service {
    fn start(
        &mut self,
        phase: &'static str,
        progress: Option<Arc<ScanProgress>>,
        task: impl FnOnce() -> Result<Output> + Send + 'static,
    ) -> Result<Value> {
        let worker = thread::Builder::new()
            .name(phase.into())
            .spawn(task)
            .map_err(|e| e.to_string())?;
        self.job = Some(Job {
            phase,
            progress,
            worker,
        });
        self.preview = None;
        self.error = None;
        self.executed = None;
        self.status()
    }

    fn status(&mut self) -> Result<Value> {
        if let Some(job) = &self.job {
            if !job.worker.is_finished() {
                if let Some(progress) = &job.progress {
                    return Ok(json!({"phase":job.phase, "progress":progress.snapshot()}));
                }
                return Ok(json!({"phase":job.phase}));
            }
            let worker = self.job.take().unwrap().worker;
            match worker
                .join()
                .unwrap_or_else(|_| Err("后台任务异常结束，请重新扫描".into()))
            {
                Ok(Output::Inventory(inventory)) => self.inventory = Some(inventory),
                Ok(Output::Preview(plan)) => {
                    self.revision += 1;
                    let tick = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    self.preview = Some((format!("{tick}-{}", self.revision), plan));
                }
                Ok(Output::Executed(report)) => self.executed = Some(report),
                Err(e) => self.error = Some(e),
            }
        }
        if let Some((key, plan)) = &self.preview {
            return Ok(json!({"phase":"review","key":key,"execution":plan.preview()}));
        }
        if let Some(report) = &self.executed {
            return Ok(json!({"phase":"done","execution":report}));
        }
        if let Some(data) = &self.inventory {
            return Ok(json!({"phase":"results","scan":data.report,"error":self.error}));
        }
        let (config, _) = options("all", "")?;
        Ok(
            json!({"phase":"idle","roots":config.scan.code_roots,"older":config.scan.older,"worktreeOlder":config.scan.worktree_older,"minAge":config.scan.min_age,"error":self.error}),
        )
    }
}

impl Handler for Service {
    fn call(&mut self, method: &str, args: &[Value]) -> Result<Value> {
        if method != "status" && self.job.is_some() {
            return Err("已有任务正在执行".into());
        }
        match method {
            "status" => self.status(),
            "scan" => {
                let category = args
                    .first()
                    .and_then(Value::as_str)
                    .ok_or("请选择扫描范围")?;
                let root = args.get(1).and_then(Value::as_str).ok_or("缺少目录参数")?;
                let (config, scope) = options(category, root)?;
                self.inventory = None;
                let progress = Arc::new(ScanProgress::default());
                self.start("scanning", Some(progress.clone()), move || {
                    let report = scan_with_progress(&config, &scope, &progress)?;
                    Ok(Output::Inventory(Box::new(Inventory {
                        config,
                        scope,
                        report,
                    })))
                })
            }
            "preview" => {
                let data = self.inventory.as_ref().ok_or("请先扫描")?;
                let request = selection(&data.report, args)?;
                let (config, scope) = (data.config.clone(), data.scope.clone());
                self.start("planning", None, move || {
                    let plan = cleanup::prepare(&config, &scope, request)?;
                    Ok(Output::Preview(Box::new(plan)))
                })
            }
            "dismiss" => {
                self.preview = None;
                self.executed = None;
                self.error = None;
                self.status()
            }
            "apply" => {
                let (key, plan) = self.preview.as_ref().ok_or("请先预览")?;
                if args.len() != 1
                    || args[0].as_str() != Some(key)
                    || !plan.preview().complete
                    || !plan
                        .preview()
                        .items
                        .iter()
                        .any(|i| i.status == Outcome::Planned)
                {
                    return Err("确认已失效或没有可执行的目标".into());
                }
                let (_, plan) = self.preview.take().unwrap();
                self.inventory = None;
                self.start("applying", None, move || {
                    plan.apply()
                        .map(Output::Executed)
                        .map_err(|e| e.to_string())
                })
            }
            _ => Err("未开放的方法".into()),
        }
    }
}
