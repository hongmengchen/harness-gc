#![cfg(windows)]
use serde_json::Value;
use std::{fs, path::Path, process::Command};

#[test]
fn preview_and_explicit_apply_only_inside_fixture() {
    let temp =
        tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")).unwrap();
    let root = std::path::absolute(temp.path()).unwrap();
    let modules = root.join("demo/node_modules");
    fs::create_dir_all(&modules).unwrap();
    fs::write(root.join("demo/package.json"), "{}").unwrap();
    fs::write(modules.join("sample"), [1u8; 8192]).unwrap();
    let config = root.join("settings.toml");
    fs::write(&config, "[scan]\nolder='0s'\n").unwrap();
    let audit = root.join("hmck/harness-gc/audit.jsonl");
    let invoke = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_harness-gc"))
            .current_dir(&root)
            .env("USERPROFILE", &root)
            .env("LOCALAPPDATA", &root)
            .env("TEMP", &root)
            .env("TMP", &root)
            .args([
                "clean",
                "--artifacts-only",
                "--permanent",
                "--category",
                "artifacts",
                "--json",
                "--config",
            ])
            .arg(&config)
            .arg("--root")
            .arg(root.join("demo"))
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let preview = invoke(&[]);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    let part = &preview["items"][0];
    assert_eq!(
        Path::new(part["approved"][0]["path"].as_str().unwrap()),
        modules
    );
    assert!(modules.exists() && !audit.exists());
    let executed = invoke(&["--target", part["id"].as_str().unwrap(), "--apply"]);
    assert_eq!(executed["items"][0]["status"], "removed");
    assert!(!modules.exists() && audit.is_file());
    assert!(root.join("demo/package.json").exists());
}
