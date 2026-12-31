use crate::{
    model::GitAudit,
    platform::{self, key, normal_path},
};
use std::{
    collections::HashSet,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = io::Result<T>;
fn unavailable() -> io::Error {
    io::Error::other("Git evidence unavailable")
}

pub(crate) fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "--no-optional-locks",
            "--no-lazy-fetch",
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.hooksPath=",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "core.longpaths=true",
        ]);
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            cmd.env_remove(name);
        }
    }
    cmd.env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd
}
fn read(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(unavailable());
    }
    String::from_utf8(out.stdout).map_err(|_| unavailable())
}
fn run(root: &Path, args: &[&str]) -> Result<String> {
    read(command(root).args(args))
}

struct Registration {
    path: PathBuf,
    branch: Option<String>,
    locked: bool,
    lock_reason: Option<String>,
    detached: bool,
    prunable: bool,
    head: String,
}
fn registry(root: &Path) -> Result<Vec<Registration>> {
    let text = run(root, &["worktree", "list", "--porcelain", "-z"])?;
    text.split("\0\0")
        .filter(|s| !s.is_empty())
        .map(|record| {
            let field = |prefix: &str| record.split('\0').find_map(|s| s.strip_prefix(prefix));
            Ok(Registration {
                path: field("worktree ").ok_or_else(unavailable)?.into(),
                branch: field("branch ").map(String::from),
                lock_reason: field("locked ").map(String::from),
                locked: field("locked").is_some(),
                detached: field("detached").is_some(),
                prunable: field("prunable").is_some(),
                head: field("HEAD ").unwrap_or_default().to_owned(),
            })
        })
        .collect()
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub repo: PathBuf,
    pub admin: PathBuf,
    pub path: PathBuf,
    pub head: String,
}

pub fn stale(root: &Path) -> Result<Vec<Stale>> {
    let records = registry(root)?;
    let mut result = Vec::new();
    for record in records
        .into_iter()
        .skip(1)
        .filter(|r| r.prunable && !r.locked)
    {
        if !record.path.is_absolute() || record.path.try_exists()? {
            continue;
        }
        for item in std::fs::read_dir(root.join(".git/worktrees"))? {
            let admin = item?.path();
            let marker = admin.join("gitdir");
            if !normal_path(&marker).unwrap_or(false) {
                continue;
            }
            let content = std::fs::read_to_string(&marker)?;
            if key(Path::new(content.trim_end())) == key(&record.path.join(".git")) {
                result.push(Stale {
                    repo: root.into(),
                    admin,
                    path: platform::display_path(&record.path),
                    head: record.head.clone(),
                });
                break;
            }
        }
    }
    Ok(result)
}

pub fn broken_pointer(path: &Path) -> bool {
    let Some(root) = path
        .ancestors()
        .find(|p| std::fs::symlink_metadata(p.join(".git")).is_ok())
    else {
        return false;
    };
    if !std::fs::symlink_metadata(root.join(".git"))
        .is_ok_and(|m| m.is_file() && !platform::is_boundary(&m))
    {
        return false;
    }
    command(root)
        .args(["rev-parse", "--absolute-git-dir"])
        .stderr(Stdio::piped())
        .output()
        .is_ok_and(|o| {
            let message = String::from_utf8_lossy(&o.stderr);
            !o.status.success()
                && (message.contains("gitfile does not point to a valid repository")
                    || message.contains("invalid gitfile format"))
        })
}

pub fn ignored_dist(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    // check-ignore rejects global --literal-pathspecs. The argument here is a constant.
    let Ok(out) = command(parent)
        .args([
            "--no-literal-pathspecs",
            "check-ignore",
            "--verbose",
            "--",
            "dist/",
        ])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let output = String::from_utf8_lossy(&out.stdout);
    let Some((source, _)) = output.split_once(':') else {
        return false;
    };
    Path::new(source).ends_with(".gitignore")
        && !Path::new(source).is_absolute()
        && output
            .splitn(3, ':')
            .nth(2)
            .is_some_and(|rule| !rule.starts_with('!'))
}

pub struct Evidence {
    pub summary: GitAudit,
    pub tracked: HashSet<PathBuf>,
    pub index_lock: bool,
    pub unmerged: bool,
    pub upstream_missing: bool,
    pub hidden_changes: bool,
}

// Disable configured clean/process commands before asking Git to compare working files.
fn status(root: &Path) -> Result<usize> {
    let filters = command(root)
        .args([
            "config",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|process|required)$",
        ])
        .output()?;
    if !matches!(filters.status.code(), Some(0 | 1)) {
        return Err(unavailable());
    }
    let mut cmd = command(root);
    for name in std::str::from_utf8(&filters.stdout)
        .map_err(|_| unavailable())?
        .lines()
    {
        let (prefix, _) = name.rsplit_once('.').ok_or_else(unavailable)?;
        for suffix in ["clean=", "process=", "required=false"] {
            cmd.arg("-c").arg(format!("{prefix}.{suffix}"));
        }
    }
    let output = read(cmd.args([
        "status",
        "--porcelain=v2",
        "-z",
        "--no-renames",
        "--untracked-files=all",
        "--ignore-submodules=all",
    ]))?;
    Ok(output.split_terminator('\0').count())
}

pub fn audit(root: &Path) -> Result<Evidence> {
    if !normal_path(&root.join(".git"))? {
        return Err(unavailable());
    }
    let records = registry(root)?;
    let main = records.first().ok_or_else(unavailable)?;
    let current = records
        .iter()
        .skip(1)
        .find(|r| key(&r.path) == key(root))
        .ok_or_else(unavailable)?;
    let git_dir = PathBuf::from(run(root, &["rev-parse", "--absolute-git-dir"])?.trim_end());
    if !normal_path(&git_dir)? || !normal_path(&git_dir.join("index"))? {
        return Err(unavailable());
    }
    let head = run(root, &["rev-parse", "--verify", "HEAD"])?;
    if current.head != head.trim_end() {
        return Err(unavailable());
    }
    let dirty_count = status(root)?;
    let mut hidden_changes = false;
    let mut tracked = HashSet::new();
    for file in run(root, &["ls-files", "-v", "-z"])?.split_terminator('\0') {
        if !file.starts_with("H ") {
            hidden_changes = true;
        }
        tracked.insert(key(Path::new(file.get(2..).ok_or_else(unavailable)?)));
    }
    let branch = current
        .branch
        .as_deref()
        .and_then(|s| s.strip_prefix("refs/heads/"))
        .map(String::from);
    let contains = run(
        root,
        &[
            "for-each-ref",
            "--contains=HEAD",
            "--format=%(refname)",
            "refs/heads/",
            "refs/remotes/",
        ],
    )?;
    let local = contains.lines().any(|s| {
        matches!(s, "refs/heads/main" | "refs/heads/master") || Some(s) == main.branch.as_deref()
    });
    let remote = contains.lines().any(|s| s.starts_with("refs/remotes/"));
    let ahead = if let Some(reference) = &current.branch {
        let upstream = run(root, &["for-each-ref", "--format=%(upstream)", reference])?;
        // %(upstream) may still name a deleted ref. Keep the other independent evidence.
        if upstream.trim().is_empty()
            || !command(root)
                .args(["show-ref", "--verify", "--quiet", upstream.trim()])
                .status()?
                .success()
        {
            None
        } else {
            Some(
                run(root, &["rev-list", "--count", "@{upstream}..HEAD"])?
                    .trim()
                    .parse()
                    .map_err(|_| unavailable())?,
            )
        }
    } else {
        None
    };
    let index_lock = match std::fs::symlink_metadata(git_dir.join("index.lock")) {
        Ok(m) => {
            if !platform::is_boundary(&m) {
                let _ = platform::busy(&git_dir.join("index.lock"));
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if run(root, &["rev-parse", "HEAD"])?.trim() != current.head {
        return Err(unavailable());
    }
    Ok(Evidence {
        summary: GitAudit {
            head: current.head.clone(),
            main: platform::display_path(&main.path),
            admin: git_dir,
            lock_reason: current.lock_reason.clone(),
            branch,
            detached: current.detached,
            locked: current.locked,
            dirty_count,
            ahead,
            reachable: Some(local || remote),
        },
        tracked,
        index_lock,
        hidden_changes,
        unmerged: !current.detached && !local,
        upstream_missing: !current.detached && ahead.is_none(),
    })
}

pub fn tracked_artifact(p: &Path) -> Result<bool> {
    let parent = p.parent().ok_or_else(unavailable)?;
    for dir in parent.ancestors() {
        let dot = dir.join(".git");
        match std::fs::symlink_metadata(&dot) {
            Ok(m) if platform::is_boundary(&m) => return Err(unavailable()),
            Ok(_) => {
                let mut cmd = command(parent);
                cmd.args(["ls-files", "-z", "--"])
                    .arg(p.file_name().unwrap_or(OsStr::new(".")));
                return Ok(!read(&mut cmd)?.is_empty());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}
