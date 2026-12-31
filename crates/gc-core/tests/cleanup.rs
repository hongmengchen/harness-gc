#![cfg(windows)]
mod common;
use common::*;
use harness_gc_core::{CleanupAction::*, cleanup::*};
use std::{fs, path::Path, process::Command};

fn junction(link: &Path, external: &Path) {
    assert!(
        Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(external)
            .output()
            .unwrap()
            .status
            .success()
    );
}
fn plan(f: &Fixture, request: Request) -> ValidatedPlan {
    let p = prepare(&f.config, &f.scope, request).unwrap();
    assert!(p.preview().complete, "{:?}", p.preview());
    for i in &p.preview().items {
        for root in &i.approved {
            assert!(root.path.starts_with(&f.scope.home));
        }
    }
    p
}
fn artifacts(f: &Fixture, strategy: DisposalStrategy) -> ValidatedPlan {
    plan(
        f,
        Request {
            action: Some(ArtifactOnly),
            strategy: Some(strategy),
            ..Default::default()
        },
    )
}
fn remove(f: &Fixture, unlock: bool) -> ValidatedPlan {
    let id = f
        .run()
        .targets
        .into_iter()
        .find(|t| t.rule == "codex.worktree")
        .unwrap()
        .id;
    plan(
        f,
        Request {
            action: Some(RemoveWorktree),
            targets: vec![id],
            allow_unlock: unlock,
            ..Default::default()
        },
    )
}
fn check_junction(strategy: DisposalStrategy) {
    let f = Fixture::new();
    let modules = f.project("pnpm");
    let store = f.scope.home.join("outside");
    file(store.join("valuable"), 8192);
    fs::create_dir_all(modules.join(".pnpm")).unwrap();
    junction(&modules.join(".pnpm").join("link"), &store);
    fs::hard_link(store.join("valuable"), modules.join("shared")).unwrap();
    let p = artifacts(&f, strategy);
    assert!(p.preview().dry_run);
    assert_eq!(p.preview().items[0].status, Outcome::Planned);
    assert!(!f.scope.home.join(".local").exists());
    assert!(modules.exists());
    let result = p.apply().unwrap();
    assert_eq!(result.exit_code(), 0, "{result:?}");
    assert!(result.recommendations[0].contains("pnpm store prune"));
    assert!(!modules.exists());
    assert_eq!(fs::read(store.join("valuable")).unwrap(), vec![b'x'; 8192]);
    let schema = serde_json::from_str(include_str!(
        "../../../schemas/execution-report.v1.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    validator
        .validate(&serde_json::to_value(result).unwrap())
        .unwrap();
    let log = fs::read_to_string(
        f.scope
            .home
            .join(".local/share/hmck/harness-gc/audit.jsonl"),
    )
    .unwrap();
    assert_eq!(log.lines().count(), 1);
    for line in log.lines() {
        validator
            .validate(&serde_json::from_str(line).unwrap())
            .unwrap();
    }
}
#[test]
fn trash_recycles_directory_without_following_junction() {
    check_junction(DisposalStrategy::Trash);
}
#[test]
fn permanent_unlinks_junction_without_following() {
    check_junction(DisposalStrategy::Permanent);
}
#[test]
fn replaced_root_and_added_env_are_blocked() {
    let f = Fixture::new();
    let modules = f.project("swap");
    let external = f.scope.home.join("outside");
    file(external.join("keep"), 42);
    let p = artifacts(&f, DisposalStrategy::Permanent);
    fs::rename(&modules, f.scope.home.join("old")).unwrap();
    junction(&modules, &external);
    assert_eq!(p.apply().unwrap().exit_code(), 4);
    assert!(external.join("keep").exists());
    let w = worktree(&f);
    let p = remove(&f, false);
    assert_eq!(p.preview().items[0].status, Outcome::Planned);
    file(w.join(".env.local"), 18);
    assert_eq!(p.apply().unwrap().exit_code(), 4);
    assert!(w.join(".env.local").exists());
    assert_eq!(
        fs::read_to_string(
            f.scope
                .home
                .join(".local/share/hmck/harness-gc/audit.jsonl")
        )
        .unwrap()
        .lines()
        .count(),
        2
    );
}
#[test]
fn safe_subset_preserves_dist_env_and_source() {
    let f = Fixture::new();
    let w = worktree(&f);
    file(w.join("dist/manual"), 8192);
    file(w.join(".env"), 12);
    file(w.join("src/main.ts"), 16);
    let p = artifacts(&f, DisposalStrategy::Permanent);
    assert_eq!(p.preview().items[0].approved.len(), 1);
    let report = p.apply().unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(!w.join("node_modules").exists());
    for file in [".env", "dist/manual", "src/main.ts", ".git"] {
        assert!(w.join(file).exists());
    }
}
#[test]
fn native_remove_rejects_dirty_and_locked_then_unregisters_clean_tree() {
    let f = Fixture::new();
    let w = worktree(&f);
    let main = f.scope.home.join("repo");
    git(
        &main,
        &["worktree", "lock", "--reason", "keep", w.to_str().unwrap()],
    );
    assert_eq!(remove(&f, false).apply().unwrap().exit_code(), 4);
    file(w.join("dirty"), 1);
    assert_eq!(remove(&f, true).apply().unwrap().exit_code(), 4);
    assert!(w.exists());
    git(&w, &["add", "dirty"]);
    git(&w, &["commit", "-m", "saved"]);
    git(&w, &["update-ref", "refs/remotes/test/saved", "HEAD"]);
    let result = remove(&f, true).apply().unwrap();
    assert_eq!(result.exit_code(), 0, "{result:?}");
    assert!(!w.exists());
    assert!(main.join(".git").exists());
}
#[test]
fn target_replaced_with_regular_directory_and_partial_batch() {
    let f = Fixture::new();
    let a = f.project("a");
    let b = f.project("b");
    let p = artifacts(&f, DisposalStrategy::Permanent);
    fs::rename(&a, f.scope.home.join("old")).unwrap();
    fs::create_dir(&a).unwrap();
    let report = p.apply().unwrap();
    assert_eq!(report.exit_code(), 5, "{report:?}");
    assert!(a.exists());
    assert!(!b.exists());
}
#[test]
fn readonly_long_paths_preserve_store_attributes() {
    let f = Fixture::new();
    let modules = f.project("long");
    let path = modules
        .join("deep".repeat(40))
        .join("deep".repeat(40))
        .join("file");
    file(&path, 8192);
    let store = f.scope.home.join("store");
    fs::hard_link(&path, &store).unwrap();
    let mut permissions = fs::metadata(&store).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&store, permissions).unwrap();
    let result = artifacts(&f, DisposalStrategy::Permanent).apply().unwrap();
    assert_eq!(result.exit_code(), 0, "{result:?}");
    assert!(!modules.exists());
    assert!(fs::metadata(store).unwrap().permissions().readonly());
}
#[test]
fn prune_verifies_full_repository_impact() {
    let f = Fixture::new();
    let main = f.scope.home.join("code/repo");
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-b", "main"]);
    git(&main, &["commit", "--allow-empty", "-m", "init"]);
    for name in ["one", "two"] {
        let w = f.scope.home.join(name);
        git(
            &main,
            &["worktree", "add", "--detach", w.to_str().unwrap(), "HEAD"],
        );
        fs::rename(&w, f.scope.home.join(format!("moved-{name}"))).unwrap();
    }
    let r = f.run();
    assert_eq!(r.targets.len(), 2, "{r:?}");
    let request = Request {
        action: Some(PruneMetadata),
        targets: vec![r.targets[0].id.clone()],
        ..Default::default()
    };
    assert_eq!(plan(&f, request).apply().unwrap().exit_code(), 4);
    assert_eq!(f.run().targets.len(), 2);
    let request = Request {
        action: Some(PruneMetadata),
        ..Default::default()
    };
    let result = plan(&f, request).apply().unwrap();
    assert_eq!(result.exit_code(), 0, "{result:?}");
    assert!(f.run().targets.is_empty());
    assert!(f.scope.home.join("moved-one/.git").exists());
}

#[test]
fn recycle_failure_leaves_the_directory_in_place() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let f = Fixture::new();
    let modules = f.project("locked");
    file(modules.join("keep"), 8192);
    let p = artifacts(&f, DisposalStrategy::Trash);
    let _guard = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&modules)
        .unwrap();
    let report = p.apply().unwrap();
    assert_eq!(report.items[0].status, Outcome::Failed, "{report:?}");
    assert_eq!(fs::read(modules.join("keep")).unwrap(), vec![b'x'; 8192]);
}

#[test]
fn swapped_artifact_and_new_sensitive_file_block_entire_worktree_plan() {
    let f = Fixture::new();
    let w = worktree(&f);
    let modules = w.join("node_modules");
    let p = artifacts(&f, DisposalStrategy::Permanent);
    file(w.join(".env.local"), 10);
    assert_eq!(p.apply().unwrap().exit_code(), 4);
    assert!(modules.is_dir());
    let p = artifacts(&f, DisposalStrategy::Permanent);
    let external = f.scope.home.join("external");
    fs::rename(&modules, &external).unwrap();
    junction(&modules, &external);
    assert_eq!(p.apply().unwrap().exit_code(), 4);
    assert!(external.join("test/fixture.pem").exists());
}

#[test]
fn remove_cache_is_explicitly_scoped_and_audited() {
    let f = Fixture::new();
    let item = f.scope.temp.join("playwright-test");
    file(item.join("cache"), 8192);
    let other = f.scope.temp.join("playwright-second");
    file(other.join("cache"), 8192);
    let id = f
        .run()
        .targets
        .into_iter()
        .find(|t| t.path == item)
        .unwrap()
        .id;
    let p = plan(
        &f,
        Request {
            targets: vec![id],
            strategy: Some(DisposalStrategy::Permanent),
            ..Default::default()
        },
    );
    assert_eq!(p.preview().items.len(), 1);
    assert_eq!(p.preview().items[0].action, RemoveCache);
    let result = p.apply().unwrap();
    assert_eq!(result.exit_code(), 0, "{result:?}");
    assert!(other.exists());
    assert!(!item.exists());
}
