mod hd_service;

use clap::{Args, Parser, Subcommand};
use harness_gc_core::{
    CleanupAction, Config, ScanReport, Scope,
    cleanup::{self, DisposalStrategy, ExecutionReport, Request},
    scan,
};
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    name = "harness-gc",
    version,
    about = "Agent workspace and cache inventory and cleanup"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Inspect targets and estimate their reclaimable allocation. Always dry-run.
    Scan(Options),
    /// Preview cache or worktree cleanup. Only --apply can execute it.
    Clean(Clean),
    /// Audit stale Git registrations by repository.
    PruneWorktrees(Execution),
    /// Create a user configuration without overwriting an existing file.
    InitConfig,
    #[command(hide = true)]
    HdService,
}
#[derive(Args, Default)]
struct Options {
    #[arg(long)]
    json: bool,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    config: Option<PathBuf>,
    /// Replace development roots. Repeat for multiple roots.
    #[arg(long)]
    root: Vec<PathBuf>,
    #[arg(long)]
    older: Option<String>,
    #[arg(long)]
    worktree_older: Option<String>,
    #[arg(long)]
    min_age: Option<String>,
    #[arg(long,value_parser=["worktrees","temp","history","artifacts"])]
    category: Option<String>,
    #[arg(long)]
    rule: Option<String>,
    #[arg(long)]
    include_playwright_browsers: bool,
}
#[derive(Args)]
struct Execution {
    #[command(flatten)]
    options: Options,
    /// Exact target ID from scan --json. Repeat to select multiple targets.
    #[arg(long = "target")]
    targets: Vec<String>,
    #[arg(long, conflicts_with = "dry_run")]
    apply: bool,
}
#[derive(Args)]
struct Clean {
    #[command(flatten)]
    execution: Execution,
    #[arg(long, conflicts_with = "remove_worktree")]
    artifacts_only: bool,
    #[arg(long,requires="targets",conflicts_with_all=["permanent","trash"])]
    remove_worktree: bool,
    #[arg(long, requires = "remove_worktree")]
    allow_unlock: bool,
    #[arg(long, conflicts_with = "trash")]
    permanent: bool,
    #[arg(long)]
    trash: bool,
}
fn settings(options: Options) -> Result<(Config, Scope), String> {
    let mut scope = Scope::system()?;
    let explicit = options.config.is_some();
    let path = options
        .config
        .unwrap_or_else(|| scope.home.join(".config/hmck/harness-gc/config.toml"));
    let mut config = match fs::read_to_string(&path) {
        Ok(text) => Config::parse(&text)?,
        Err(e) if !explicit && e.kind() == io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !options.root.is_empty() {
        config.scan.code_roots = options.root;
    }
    if let Some(age) = options.older {
        config.scan.older = age;
    }
    if let Some(age) = options.worktree_older {
        config.scan.worktree_older = age;
    }
    if let Some(age) = options.min_age {
        config.scan.min_age = age;
    }
    config.runtime.playwright_browsers |= options.include_playwright_browsers;
    scope.category = options.category;
    scope.rule = options.rule;
    Ok((config, scope))
}
fn size(n: u64) -> String {
    let mut size = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if size < 1024.0 || unit == "TiB" {
            return format!("{size:.2} {unit}");
        }
        size /= 1024.;
    }
    unreachable!()
}
fn render(report: &ScanReport, json: bool) -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    if json {
        serde_json::to_writer(&mut out, report)?;
        writeln!(out)?;
    } else {
        writeln!(
            out,
            "Dry run | {} targets | {} logical | {} exclusive | {} default reclaimable",
            report.summary.total_targets,
            size(report.summary.total_size.logical_bytes),
            size(report.summary.total_size.exclusive_bytes),
            size(report.summary.reclaimable_default.exclusive_bytes)
        )?;
        writeln!(
            out,
            "{:>13} {:>13} {:>13}  {:25} Path",
            "Logical", "Exclusive", "Shared", "Rule"
        )?;
        for t in &report.targets {
            writeln!(
                out,
                "{:>13} {:>13} {:>13}  {:25} {}",
                size(t.size.logical_bytes),
                size(t.size.exclusive_bytes),
                size(t.size.shared_bytes),
                t.rule,
                t.path.display()
            )?;
            for a in &t.actions {
                writeln!(
                    out,
                    "    {:?}{} {:?}  {}  {}",
                    a.action,
                    if a.default { "*" } else { "" },
                    a.status,
                    size(a.estimate.exclusive_bytes),
                    a.reasons.join(", ")
                )?;
            }
        }
        writeln!(
            out,
            "* default action. Estimates assume permanent removal. Shared pnpm files may require pnpm store prune."
        )?;
        for issue in &report.issues {
            writeln!(out, "Incomplete: {issue}")?;
        }
    }
    out.flush()
}
fn render_execution(report: &ExecutionReport, json: bool) -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    if json {
        serde_json::to_writer(&mut out, report)?;
        writeln!(out)?;
    } else {
        writeln!(
            out,
            "{} | {} targets | estimated allocation {}",
            if report.dry_run {
                "Preview"
            } else {
                "Execution"
            },
            report.items.len(),
            size(report.estimated_bytes)
        )?;
        for item in &report.items {
            writeln!(
                out,
                "{:?} {:?} {} {} {}",
                item.status,
                item.action,
                item.id,
                size(item.estimated_bytes),
                item.reasons.join(", ")
            )?;
            for part in &item.approved {
                writeln!(out, "  {}", part.path.display())?;
            }
        }
        for line in &report.recommendations {
            writeln!(out, "{line}")?;
        }
        for line in &report.issues {
            writeln!(out, "Incomplete: {line}")?;
        }
    }
    out.flush()
}
fn execute(args: Execution, mut request: Request) -> Result<u8, String> {
    let json = args.options.json;
    let (config, scope) = settings(args.options)?;
    request.targets = args.targets;
    let plan = cleanup::prepare(&config, &scope, request)?;
    let result;
    let report = if args.apply {
        result = match plan.apply() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Audit error: {e}");
                return Ok(1);
            }
        };
        &result
    } else {
        plan.preview()
    };
    render_execution(report, json).map_err(|e| e.to_string())?;
    Ok(report.exit_code())
}
fn run() -> Result<u8, String> {
    match Cli::parse().command {
        Command::HdService => {
            harness_native_plugin::run("harness-gc", hd_service::Service::default())?;
            Ok(0)
        }
        Command::InitConfig => {
            let path = Scope::system()?
                .home
                .join(".config/hmck/harness-gc/config.toml");
            fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            let mut file =
                fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            file.write_all(include_bytes!("../../../examples/config.toml"))
                .map_err(|e| e.to_string())?;
            println!("{}", path.display());
            Ok(0)
        }
        Command::Scan(options) => {
            let json = options.json;
            let (config, scope) = settings(options)?;
            let report = scan(&config, &scope)?;
            if let Err(e) = render(&report, json) {
                if e.kind() != io::ErrorKind::BrokenPipe {
                    return Err(e.to_string());
                }
            }
            Ok(if report.complete { 0 } else { 3 })
        }
        Command::PruneWorktrees(args) => execute(
            args,
            Request {
                action: Some(CleanupAction::PruneMetadata),
                ..Default::default()
            },
        ),
        Command::Clean(clean) => {
            let action = if clean.remove_worktree {
                Some(CleanupAction::RemoveWorktree)
            } else if clean.artifacts_only {
                Some(CleanupAction::ArtifactOnly)
            } else {
                None
            };
            let strategy = if clean.permanent {
                Some(DisposalStrategy::Permanent)
            } else if clean.trash {
                Some(DisposalStrategy::Trash)
            } else {
                None
            };
            execute(
                clean.execution,
                Request {
                    action,
                    strategy,
                    allow_unlock: clean.allow_unlock,
                    ..Default::default()
                },
            )
        }
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
