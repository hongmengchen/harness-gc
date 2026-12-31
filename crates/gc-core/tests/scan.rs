mod common;
use common::*;
use harness_gc_core::{Config, SafetyStatus::*, ScanReport, ScanTarget};
use std::{fs, path::Path, process::Command};
fn target<'a>(r: &'a ScanReport, rule: &str) -> &'a ScanTarget {
    r.targets.iter().find(|t| t.rule == rule).unwrap()
}

#[test]
fn progress_counts_entries_and_finishes_with_the_reported_targets() {
    let f = Fixture::new();
    let modules = f.project("progress");
    file(modules.join("one"), 8192);
    fs::hard_link(modules.join("one"), modules.join("two")).unwrap();
    let progress = harness_gc_core::ScanProgress::default();
    assert_eq!(progress.snapshot().stage, "discovery");
    let report = harness_gc_core::scan_with_progress(&f.config, &f.scope, &progress).unwrap();
    let end = progress.snapshot();
    assert_eq!(end.stage, "accounting");
    assert_eq!(end.total, 1);
    assert_eq!(end.completed, report.targets.len());
    assert!(end.entries >= 5);
    assert_eq!(report.summary.total_size, f.run().summary.total_size);
}

#[test]
fn shared_links_across_targets_use_union_not_sum() {
    let mut f = Fixture::new();
    let a = f.project("a").join("a");
    let b = f.project("b").join("b");
    file(&a, 16384);
    fs::hard_link(&a, &b).unwrap();
    f.config.scan.code_roots.push(f.scope.home.join("code/a"));
    let r = f.run();
    assert_eq!(r.targets.len(), 2);
    let allocation = r.targets[0].size.shared_bytes;
    assert!(allocation > 0);
    assert!(r.targets.iter().all(|t| t.size.exclusive_bytes == 0));
    assert_eq!(r.summary.total_size.logical_bytes, 32768);
    assert_eq!(r.summary.total_size.exclusive_bytes, allocation);
    assert_eq!(r.summary.reclaimable_default.exclusive_bytes, allocation);
    fs::hard_link(&a, f.scope.home.join("store")).unwrap();
    let r = f.run();
    assert_eq!(r.summary.total_size.shared_bytes, allocation);
    assert_eq!(r.summary.reclaimable_default.exclusive_bytes, 0);
    assert_eq!(r.summary.reclaimable_default.shared_bytes, allocation);
}

#[test]
fn junctions_and_root_aliases_are_never_followed() {
    let mut f = Fixture::new();
    let modules = f.project("with space");
    let outside = f.scope.home.join("outside");
    file(outside.join("package.json"), 2);
    file(outside.join("node_modules/secret"), 8192);
    let link = modules.join("junction");
    #[cfg(windows)]
    assert!(
        Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap()
            .status
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    file(modules.join("ordinary"), 17);
    let r = f.run();
    assert_eq!(r.summary.total_size.logical_bytes, 17);
    assert!(
        r.targets[0]
            .findings
            .iter()
            .any(|e| e.code == "reparse_point")
    );
    f.config.scan.code_roots = vec![link.clone(), link.join("node_modules")];
    assert!(f.run().targets.is_empty());
    assert!(outside.join("node_modules/secret").exists());
}

#[test]
fn absolute_protection_history_and_sqlite_sidecars() {
    let mut f = Fixture::new();
    let h = &f.scope.home;
    f.config.claude.large_session_mb = 0;
    for name in [
        ".claude/projects/a/memory/MEMORY.md",
        ".claude/projects/a/memory/hidden.jsonl",
        ".codex/config.toml",
        ".claude.json",
    ] {
        file(h.join(name), 8192);
    }
    file(h.join(".claude/projects/a/session.jsonl"), 10);
    file(h.join(".claude/file-history/session/backup"), 12);
    file(h.join(".local/share/opencode/snapshot/data"), 14);
    for suffix in ["", "-wal", "-shm"] {
        file(h.join(format!(".context-mode/demo/context.db{suffix}")), 16);
    }
    let r = f.run();
    assert_eq!(r.targets.len(), 4);
    assert_eq!(target(&r, "context.database").size.logical_bytes, 48);
    for rule in ["context.database", "claude.sessions", "opencode.snapshot"] {
        assert_eq!(target(&r, rule).actions[0].status, ReportOnly);
    }
    assert_eq!(target(&r, "claude.file_history").actions[0].status, Blocked);
    f.config.claude.file_history_older = "0s".into();
    let r = f.run();
    let a = &target(&r, "claude.file_history").actions[0];
    assert!(!a.default);
    assert_eq!(r.summary.reclaimable_default.logical_bytes, 0);
    let json = serde_json::to_string(&r).unwrap();
    assert!(!json.contains("hidden.jsonl") && !json.contains("xxxxxxxx"));
}

#[test]
fn config_and_schema_contract() {
    let config = Config::parse(include_str!("../../../examples/config.toml")).unwrap();
    assert_eq!(config.claude.file_history_older, "30d");
    assert_eq!(Config::default().claude.file_history_older, "30d");
    assert!(Config::parse("[scan]\nolder='bogus'").is_err());
    let f = Fixture::new();
    file(f.project("demo").join("item"), 512);
    file(f.scope.home.join(".context-mode/context.db"), 64);
    let mut value = serde_json::to_value(f.run()).unwrap();
    let schema =
        serde_json::from_str(include_str!("../../../schemas/scan-report.v1.schema.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    validator.validate(&value).unwrap();
    value["dry_run"] = false.into();
    assert!(!validator.is_valid(&value));
    value["dry_run"] = true.into();
    value["summary"]["total_size"]["logical_bytes"] = (-1).into();
    assert!(!validator.is_valid(&value));
}

#[test]
fn missing_upstream_retains_git_evidence_and_ahead_is_blocked() {
    let f = Fixture::new();
    let w = worktree(&f);
    git(&w, &["switch", "-c", "feature"]);
    git(&w, &["config", "branch.feature.remote", "."]);
    git(&w, &["config", "branch.feature.merge", "refs/heads/gone"]);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert_eq!(t.git.as_ref().unwrap().ahead, None);
    assert_eq!(t.actions[1].status, Unknown);
    assert_eq!(t.actions[0].status, Eligible);
    git(&w, &["config", "branch.feature.merge", "refs/heads/main"]);
    git(&w, &["commit", "--allow-empty", "-m", "ahead"]);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert_eq!(t.git.as_ref().unwrap().ahead, Some(1));
    assert!(t.actions[1].reasons.contains(&"unpushed_commits"));
    assert_eq!(t.actions[0].status, Eligible);
}

#[cfg(windows)]
#[test]
fn temp_short_and_long_names_are_deduplicated() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let mut f = Fixture::new();
    let local = f.scope.home.join("Long local directory");
    let temp = local.join("Temp");
    file(temp.join("playwright-demo/file"), 128);
    let name: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
    let mut buffer = vec![0u16; 32768];
    let len = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
            name.as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
        )
    } as usize;
    assert!(len > 0 && len < buffer.len());
    f.scope.temp = std::ffi::OsString::from_wide(&buffer[..len]).into();
    f.scope.local_app_data = Some(local);
    let r = f.run();
    assert_eq!(r.summary.total_size.logical_bytes, 128);
    assert_eq!(r.targets.len(), 1);
    assert_eq!(r.targets[0].path, temp.join("playwright-demo"));
}

#[test]
fn detached_clean_dirty_ignored_and_unreachable_are_independent() {
    let f = Fixture::new();
    let w = worktree(&f);
    let index = f.scope.home.join("repo/.git/worktrees");
    let index = fs::read_dir(index)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("index");
    let before = (
        fs::read(&index).unwrap(),
        fs::metadata(&index).unwrap().modified().unwrap(),
    );
    file(w.join(".env.example"), 3);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert!(t.git.as_ref().unwrap().detached);
    assert_eq!(t.artifacts.len(), 1);
    assert_eq!(t.actions[1].status, Eligible, "{t:?}");
    assert!(t.findings.iter().any(|f| f.code == "env_template"));
    assert_eq!(r.summary.reclaimable_default.logical_bytes, 8212);
    assert_eq!(
        before,
        (
            fs::read(&index).unwrap(),
            fs::metadata(&index).unwrap().modified().unwrap()
        )
    );
    let schema =
        serde_json::from_str(include_str!("../../../schemas/scan-report.v1.schema.json")).unwrap();
    jsonschema::validate(&schema, &serde_json::to_value(&r).unwrap()).unwrap();
    file(w.join(".env.production.local"), 7);
    file(w.join("settings.local.json"), 9);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert_eq!(t.git.as_ref().unwrap().dirty_count, 0);
    assert_eq!(t.actions[1].status, Blocked);
    assert!(t.actions[1].reasons.contains(&"sensitive_ignored_file"));
    assert_eq!(t.actions[0].status, Eligible);
    file(w.join("AGENTS.md"), 16);
    file(w.join("untracked"), 2);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert_eq!(t.git.as_ref().unwrap().dirty_count, 2);
    assert!(
        t.actions[1].reasons.contains(&"dirty") && t.actions[1].reasons.contains(&"protected_path")
    );
    assert_eq!(t.actions[0].status, Eligible);
    git(&w, &["add", "AGENTS.md", "untracked"]);
    git(&w, &["commit", "-m", "detached"]);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert!(t.actions[1].reasons.contains(&"unreachable_head"));
}

#[test]
fn recent_temp_and_non_artifact_names_are_filtered() {
    let mut f = Fixture::new();
    f.config.scan.min_age = "24h".into();
    file(f.scope.temp.join("_MEI123/example.dll"), 64);
    file(f.scope.temp.join("playwright-123/temp"), 8);
    file(f.scope.home.join("code/no-signature/target/secret"), 7);
    let r = f.run();
    assert_eq!(r.targets.len(), 2);
    assert!(
        r.targets
            .iter()
            .all(|t| t.actions[0].reasons.contains(&"too_recent"))
    );
}
#[cfg(windows)]
#[test]
fn trailing_period_uses_verbatim_filename() {
    let f = Fixture::new();
    let modules = f.project("verbatim");
    let exact = fs::canonicalize(&modules).unwrap().join("odd.");
    fs::write(exact, [1u8; 4096]).unwrap();
    assert_eq!(f.run().summary.total_size.logical_bytes, 4096);
}

#[cfg(windows)]
#[test]
fn long_paths_and_open_sentinels() {
    let f = Fixture::new();
    let m = f.project("deep");
    file(
        m.join("a".repeat(140)).join("b".repeat(140)).join("file"),
        8,
    );
    let sentinel = m.join(".cargo-lock");
    file(&sentinel, 2);
    let _held = fs::File::open(&sentinel).unwrap();
    let r = f.run();
    let t = &r.targets[0];
    assert_eq!(t.size.logical_bytes, 10);
    assert_eq!(t.actions[0].status, Blocked);
    assert!(t.actions[0].reasons.contains(&"file_in_use"));
}

#[test]
fn independent_children_and_dist_evidence() {
    let f = Fixture::new();
    let w = worktree(&f);
    file(w.join("dist/bundle"), 8192);
    file(w.join(".env.local"), 1);
    file(w.join(".next/cache/.git/HEAD"), 10);
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert_eq!(t.actions[0].status, Eligible);
    assert_eq!(t.actions[0].estimate.logical_bytes, 8212);
    assert!(t.findings.iter().any(|e| e.code == "nested_repository"
        && e.relative_path.as_deref() == Some(Path::new(".next/cache/.git"))));
    fs::write(w.join(".gitignore"), "node_modules/\ndist/\n.env*\n").unwrap();
    let r = f.run();
    let t = target(&r, "codex.worktree");
    assert_eq!(t.actions[0].estimate.logical_bytes, 8212 + 8192, "{t:?}");
    file(w.join("dist/.env"), 16);
    let r = f.run();
    assert_eq!(
        target(&r, "codex.worktree").actions[0]
            .estimate
            .logical_bytes,
        8212
    );
}

#[test]
fn broken_pointer_is_local_to_target() {
    let f = Fixture::new();
    let modules = f.project("dangling");
    fs::write(
        modules.parent().unwrap().join(".git"),
        "gitdir: ../missing\n",
    )
    .unwrap();
    let r = f.run();
    let t = target(&r, "artifact.node");
    assert_eq!(t.actions[0].status, Blocked);
    assert!(t.findings.iter().any(|x| x.code == "broken_git_pointer"));
}
