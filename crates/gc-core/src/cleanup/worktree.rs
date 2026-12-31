use crate::{
    git::{self, Stale},
    model::GitAudit,
    platform,
};
use std::{collections::HashSet, io, path::Path, process::Stdio};

fn changed() -> io::Error {
    io::Error::other("Git registration or approved scope changed")
}

pub(super) fn remove(
    path: &Path,
    id: platform::FileIdentity,
    expected: &GitAudit,
    allow_unlock: bool,
) -> io::Result<()> {
    if !platform::normal_path(&expected.main)?
        || git::audit(path)?.summary != *expected
        || expected.dirty_count != 0
    {
        return Err(changed());
    }
    super::backend::verify(path, id)?;
    let run = |args: &[&str]| {
        git::command(&expected.main)
            .args(args)
            .arg(path)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if expected.locked && (!allow_unlock || !run(&["worktree", "unlock"])) {
        return Err(changed());
    }
    if super::backend::verify(path, id).is_err() || !run(&["worktree", "remove"]) {
        if expected.locked {
            let mut args = vec!["worktree", "lock"];
            if let Some(reason) = expected.lock_reason.as_deref() {
                args.extend(["--reason", reason]);
            }
            if !run(&args) {
                return Err(io::Error::other(
                    "remove failed and Git lock restoration failed",
                ));
            }
        }
        return Err(io::Error::other("git worktree remove failed"));
    }
    if path.try_exists()? || expected.admin.try_exists()? {
        return Err(changed());
    }
    Ok(())
}

// Git prune is repository-wide. Always compare the complete dry-run output
// to the approved admin directory names, never to a worktree basename.
pub(super) fn check_prune(records: &[&Stale]) -> io::Result<()> {
    let root = &records[0].repo;
    if !platform::normal_path(&root.join(".git/worktrees"))? {
        return Err(changed());
    }
    let current = git::stale(root)?;
    let mut expected = HashSet::new();
    for r in records {
        if r.repo != *root
            || !current.contains(r)
            || !platform::normal_path(&r.admin)?
            || r.path.try_exists()?
        {
            return Err(changed());
        }
        expected.insert(
            r.admin
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(changed)?,
        );
    }
    let out = git::command(root)
        .args(["worktree", "prune", "--dry-run", "--verbose"])
        .stderr(Stdio::piped())
        .output()?;
    if !out.status.success() {
        return Err(changed());
    }
    for bytes in [&out.stdout, &out.stderr] {
        for line in std::str::from_utf8(bytes).map_err(|_| changed())?.lines() {
            let (name, _) = line
                .strip_prefix("Removing worktrees/")
                .and_then(|s| s.split_once(": "))
                .ok_or_else(changed)?;
            if !expected.remove(name) {
                return Err(changed());
            }
        }
    }
    if !expected.is_empty() {
        return Err(changed());
    }
    Ok(())
}

pub(super) fn prune(records: &[&Stale]) -> io::Result<()> {
    // The caller has just validated the entire group, including Git dry-run output.
    if !git::command(&records[0].repo)
        .args(["worktree", "prune", "--verbose"])
        .output()?
        .status
        .success()
    {
        return Err(changed());
    }
    for r in records {
        if r.admin.try_exists()? {
            return Err(changed());
        }
    }
    Ok(())
}
