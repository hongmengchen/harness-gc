use harness_gc_core::{Config, ScanReport, Scope, scan};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

pub struct Fixture {
    _temp: TempDir,
    pub scope: Scope,
    pub config: Config,
}
pub fn file(p: impl AsRef<Path>, bytes: usize) {
    fs::create_dir_all(p.as_ref().parent().unwrap()).unwrap();
    fs::write(p, vec![b'x'; bytes]).unwrap();
}
impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .unwrap();
        let home = std::path::absolute(temp.path()).unwrap();
        let root = home.join("code");
        fs::create_dir(&root).unwrap();
        let mut config = Config::default();
        config.scan.code_roots = vec![root];
        config.scan.worktree_older = "0s".into();
        config.scan.older = "0s".into();
        config.scan.min_age = "0s".into();
        Self {
            _temp: temp,
            scope: Scope {
                temp: home.join("tmp"),
                home,
                local_app_data: None,
                category: None,
                rule: None,
            },
            config,
        }
    }
    pub fn run(&self) -> ScanReport {
        let r = scan(&self.config, &self.scope).unwrap();
        assert!(r.complete, "{:?}", r.issues);
        assert!(r.dry_run);
        r
    }
    pub fn project(&self, name: &str) -> PathBuf {
        let dir = self.scope.home.join("code").join(name);
        file(dir.join("package.json"), 2);
        let modules = dir.join("node_modules");
        fs::create_dir_all(&modules).unwrap();
        modules
    }
}
pub fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}
pub fn worktree(f: &Fixture) -> PathBuf {
    let main = f.scope.home.join("repo");
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-b", "main"]);
    fs::write(
        main.join(".gitignore"),
        "node_modules/\n.env*\nsettings.local.json\n",
    )
    .unwrap();
    for name in [
        "package.json",
        "AGENTS.md",
        ".mcp.json",
        "CLAUDE.md",
        "settings.json",
        "mcp.json",
    ] {
        file(main.join(name), 4);
    }
    git(&main, &["add", "."]);
    git(&main, &["commit", "-m", "initial"]);
    let worktree = f.scope.home.join(".codex/worktrees/a12f/demo project");
    git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            worktree.to_str().unwrap(),
            "HEAD",
        ],
    );
    file(worktree.join("node_modules/test/fixture.pem"), 8192);
    file(worktree.join("node_modules/test/.npmrc"), 20);
    worktree
}
